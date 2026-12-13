use std::net::{IpAddr, UdpSocket};

use athenaeum::{app, config, lifespan};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    lifespan::run(&config::db_path())?;
    let port: u16 = std::env::var("ATHENAEUM_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8000);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    println!("athenaeum on http://localhost:{port}/");
    if let Some(ip) = lan_ip() {
        println!("athenaeum on http://{ip}:{port}/");
    }
    axum::serve(listener, app::router()).await?;
    Ok(())
}

/// The address this host reaches the network with. Connecting a UDP socket sends no packet.
fn lan_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}
