//! One paced, retrying request at a time, and the rules about who gets the login cookie.

use std::io;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use url::Url;

const DEFAULT_BASE: &str = "https://bandcamp.com";
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0";
const MIN_GAP: Duration = Duration::from_secs(2);
const MAX_GAP: Duration = Duration::from_secs(10);
const RETRIES: u32 = 4;

/// Why something stopped. `Item` is about one purchase; the rest end the run.
#[derive(Debug, PartialEq)]
pub enum Error {
    Expired,
    Blocked,
    Offline,
    DiskFull,
    /// The password store is locked or unavailable.
    Store,
    Item(String),
    /// Missing login or a missing choice.
    Usage(String),
    /// Something on this computer that waiting won't fix.
    Fatal(String),
}

impl Error {
    pub fn exit_code(&self) -> u8 {
        match self {
            Error::Expired | Error::Usage(_) => 2,
            _ => 1,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Expired => f.write_str(
                "Your Bandcamp login has expired. Run `bcsync login` and copy the cookie again.",
            ),
            Error::Blocked => f.write_str(
                "Bandcamp is blocking automated requests for now. Try again later; your login is fine to keep.",
            ),
            Error::Offline => f.write_str("Can't reach Bandcamp. Check your internet connection."),
            Error::DiskFull => f.write_str(
                "Not enough free disk space (bcsync keeps 1 GB free). Make room and sync again.",
            ),
            Error::Store => f.write_str(
                "Your computer's password store is locked or unavailable. Unlock it (on Linux, log in to the desktop) and try again.",
            ),
            Error::Item(m) | Error::Usage(m) | Error::Fatal(m) => f.write_str(m),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Error::DiskFull,
            _ => Error::Item(format!("file error: {e}")),
        }
    }
}

pub trait Clock {
    /// Time since some fixed start.
    fn now(&self) -> Duration;
    fn sleep(&self, d: Duration);
}

pub struct SystemClock(pub Instant);

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d)
    }
}

/// Keeps requests apart, more so after Bandcamp pushes back.
struct Pacer {
    gap: Duration,
    last: Option<Duration>,
}

impl Pacer {
    fn wait(&self, clock: &dyn Clock) {
        if let Some(last) = self.last {
            let left = (last + self.gap).saturating_sub(clock.now());
            if !left.is_zero() {
                clock.sleep(left);
            }
        }
    }
    fn slow_down(&mut self) {
        self.gap = self.gap.mul_f64(1.5).min(MAX_GAP);
    }
    fn succeeded(&mut self) {
        self.gap = self.gap.mul_f64(0.97).max(MIN_GAP);
    }
}

fn backoff(retry: u32, retry_after: Option<Duration>, jitter: Duration) -> Duration {
    let base = Duration::from_secs(1 << retry.min(6)).min(Duration::from_secs(60));
    (base + jitter).max(retry_after.unwrap_or_default())
}

/// Why one try didn't produce an answer.
pub enum Fail {
    /// No answer in time.
    Timeout,
    /// The answer stopped arriving.
    Stalled,
    /// The connection broke partway.
    Broken,
    Stop(Error),
}

impl Fail {
    pub fn reading(e: io::Error) -> Fail {
        match e.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Fail::Stalled,
            _ => Fail::Broken,
        }
    }
}

pub struct Http {
    agent: ureq::Agent,
    cookie: String,
    pub base: Url,
    /// A loopback stand-in for Bandcamp: no waiting.
    test: bool,
    clock: Box<dyn Clock>,
    pacer: Pacer,
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

fn gets_cookie(url: &Url, base: &Url, test: bool) -> bool {
    if test {
        return url.origin() == base.origin();
    }
    url.scheme() == "https"
        && url
            .domain()
            .is_some_and(|d| d == "bandcamp.com" || d.ends_with(".bandcamp.com"))
}

impl Http {
    pub fn new(cookie: String) -> Result<Http, Error> {
        let over = std::env::var("BCSYNC_BASE_URL").ok();
        let test = over.is_some();
        let base = Url::parse(over.as_deref().unwrap_or(DEFAULT_BASE))
            .ok()
            .filter(|u| !test || is_loopback(u))
            .ok_or_else(|| {
                Error::Usage("BCSYNC_BASE_URL only accepts an address on this computer.".into())
            })?;
        let agent = ureq::AgentBuilder::new()
            // Redirects are followed by hand so the cookie is checked at every hop.
            .redirects(0)
            .timeout_connect(Duration::from_secs(30))
            // Per read, so a large download has no overall limit.
            .timeout_read(Duration::from_secs(60))
            .timeout_write(Duration::from_secs(60))
            .user_agent(USER_AGENT)
            .build();
        Ok(Http {
            agent,
            cookie,
            base,
            test,
            clock: Box::new(SystemClock(Instant::now())),
            pacer: Pacer {
                gap: MIN_GAP,
                last: None,
            },
        })
    }

    pub fn sleep(&self, d: Duration) {
        if !self.test {
            self.clock.sleep(d);
        }
    }

    /// Send, follow redirects and hand the answer to `read`, retrying as a whole.
    pub fn request<T>(
        &mut self,
        url: &Url,
        body: Option<&serde_json::Value>,
        mut read: impl FnMut(ureq::Response) -> Result<T, Fail>,
    ) -> Result<T, Error> {
        let mut retry = 0;
        loop {
            let mut retry_after = None;
            let result = match self.send(url, body) {
                Ok(r) if r.status() == 429 || r.status() == 503 => {
                    retry_after = r
                        .header("retry-after")
                        .and_then(|v| v.trim().parse().ok())
                        .map(Duration::from_secs);
                    self.pacer.slow_down();
                    Err(None)
                }
                Ok(r) => read(r).map_err(Some),
                Err(f) => Err(Some(f)),
            };
            self.pacer.last = Some(self.clock.now());
            let give_up = match result {
                Ok(value) => {
                    self.pacer.succeeded();
                    return Ok(value);
                }
                Err(Some(Fail::Stop(e))) => return Err(e),
                Err(None) => Error::Blocked,
                Err(Some(Fail::Timeout)) => {
                    self.pacer.slow_down();
                    Error::Offline
                }
                Err(Some(Fail::Stalled)) => {
                    self.pacer.slow_down();
                    Error::Item("Bandcamp stopped sending partway".into())
                }
                Err(Some(Fail::Broken)) => Error::Item("the connection broke off".into()),
            };
            retry += 1;
            if retry > RETRIES {
                return Err(give_up);
            }
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let jitter = Duration::from_millis(u64::from(nanos % 1000));
            self.sleep(backoff(retry, retry_after, jitter));
        }
    }

    fn send(
        &mut self,
        url: &Url,
        body: Option<&serde_json::Value>,
    ) -> Result<ureq::Response, Fail> {
        let mut url = url.clone();
        let mut body = body;
        for _ in 0..10 {
            if !self.test {
                self.pacer.wait(self.clock.as_ref());
            }
            let method = if body.is_some() { "POST" } else { "GET" };
            let mut request = self.agent.request_url(method, &url);
            if gets_cookie(&url, &self.base, self.test) {
                request = request.set("Cookie", &format!("identity={}", self.cookie));
            }
            let sent = match body {
                Some(json) => request
                    .set("Content-Type", "application/json")
                    .send_string(&json.to_string()),
                None => request.call(),
            };
            // ureq's own messages carry whole URLs, so only the kind of failure is kept.
            let response = match sent {
                Ok(r) | Err(ureq::Error::Status(_, r)) => r,
                Err(ureq::Error::Transport(t)) => return Err(transport(&t)),
            };
            self.pacer.last = Some(self.clock.now());
            if !matches!(response.status(), 301 | 302 | 303 | 307 | 308) {
                return Ok(response);
            }
            if !matches!(response.status(), 307 | 308) {
                body = None;
            }
            url = response
                .header("location")
                .and_then(|l| url.join(l).ok())
                .ok_or_else(bad_redirect)?;
        }
        Err(bad_redirect())
    }
}

fn bad_redirect() -> Fail {
    Fail::Stop(Error::Item("Bandcamp sent a broken redirect".into()))
}

fn transport(t: &ureq::Transport) -> Fail {
    let mut source = std::error::Error::source(t);
    while let Some(e) = source {
        if let Some(io) = e.downcast_ref::<io::Error>() {
            if matches!(
                io.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) {
                return Fail::Timeout;
            }
        }
        source = e.source();
    }
    match t.kind() {
        ureq::ErrorKind::Dns | ureq::ErrorKind::ConnectionFailed => Fail::Stop(Error::Offline),
        ureq::ErrorKind::Io | ureq::ErrorKind::BadStatus | ureq::ErrorKind::BadHeader => {
            Fail::Broken
        }
        _ => Fail::Stop(Error::Item(
            "Bandcamp sent a link that can't be used".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct FakeClock {
        now: Cell<Duration>,
        slept: RefCell<Vec<Duration>>,
    }

    impl Clock for FakeClock {
        fn now(&self) -> Duration {
            self.now.get()
        }
        fn sleep(&self, d: Duration) {
            self.slept.borrow_mut().push(d);
            self.now.set(self.now.get() + d);
        }
    }

    #[test]
    fn requests_are_kept_two_seconds_apart() {
        let clock = FakeClock::default();
        let mut pacer = Pacer {
            gap: MIN_GAP,
            last: None,
        };
        pacer.wait(&clock);
        pacer.last = Some(clock.now());
        clock.now.set(Duration::from_millis(500));
        pacer.wait(&clock);
        assert_eq!(*clock.slept.borrow(), [Duration::from_millis(1500)]);
        pacer.last = Some(clock.now());
        clock.now.set(clock.now() + Duration::from_secs(9));
        pacer.wait(&clock);
        assert_eq!(clock.slept.borrow().len(), 1, "already far enough apart");
    }

    #[test]
    fn gap_grows_to_ten_seconds_and_shrinks_back_to_two() {
        let mut pacer = Pacer {
            gap: MIN_GAP,
            last: None,
        };
        pacer.slow_down();
        assert_eq!(pacer.gap, Duration::from_secs(3));
        for _ in 0..10 {
            pacer.slow_down();
        }
        assert_eq!(pacer.gap, MAX_GAP);
        pacer.succeeded();
        assert_eq!(pacer.gap, MAX_GAP.mul_f64(0.97));
        for _ in 0..200 {
            pacer.succeeded();
        }
        assert_eq!(pacer.gap, MIN_GAP);
    }

    #[test]
    fn backoff_doubles_to_a_minute_and_honours_retry_after() {
        let s = Duration::from_secs;
        let waits: Vec<_> = (1..=7).map(|n| backoff(n, None, s(0))).collect();
        assert_eq!(waits, [s(2), s(4), s(8), s(16), s(32), s(60), s(60)]);
        assert_eq!(backoff(1, Some(s(30)), s(0)), s(30));
        assert_eq!(backoff(3, Some(s(1)), s(1)), s(9));
    }

    #[test]
    fn cookie_goes_to_bandcamp_over_https_only() {
        let base = Url::parse(DEFAULT_BASE).unwrap();
        let ok = |u: &str| gets_cookie(&Url::parse(u).unwrap(), &base, false);
        assert!(ok("https://bandcamp.com/x"));
        assert!(ok("https://artist.bandcamp.com/x"));
        assert!(!ok("http://bandcamp.com/x"));
        assert!(!ok("https://p4.bcbits.com/x"));
        assert!(!ok("https://bandcamp.com.evil.example/x"));
        assert!(!ok("https://evilbandcamp.com/x"));
        assert!(!ok("https://bandcamp.com@evil.example/x"));
        assert!(!ok("https://127.0.0.1/x"));

        let base = Url::parse("http://127.0.0.1:5000").unwrap();
        let ok = |u: &str| gets_cookie(&Url::parse(u).unwrap(), &base, true);
        assert!(ok("http://127.0.0.1:5000/a"));
        assert!(!ok("http://127.0.0.1:5001/a"));
    }
}
