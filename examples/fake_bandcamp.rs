//! The test fake on its own, for trying bcsync by hand:
//! `cargo run --example fake_bandcamp -- 8765`
//! then set `BCSYNC_BASE_URL=http://127.0.0.1:8765`.

#[path = "../tests/fake/mod.rs"]
mod fake;

fn main() {
    let port = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(8765);
    let server = fake::serve(
        vec![
            fake::item(1, "Ana Roxanne", "Because of a Flower"),
            fake::track(2, "Khruangbin", "Pelota"),
            fake::Item {
                no_link: true,
                ..fake::item(3, "Some Band", "Vinyl Only")
            },
        ],
        port,
    );
    println!("fake Bandcamp on {}", server.url);
    println!("made-up cookie: {}", fake::COOKIE);
    println!(
        "log the account out with: curl {}/control/expire",
        server.url
    );
    std::thread::park();
}
