use std::net::{IpAddr, UdpSocket};

use athenaeum::{app, backups, config, lifespan};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let db = config::db_path();
    lifespan::run(&db)?;
    let copies = backups::dir(&db);
    backups::run(db.clone(), copies.clone());
    let port: u16 = std::env::var("ATHENAEUM_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8000);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    println!("athenaeum on http://localhost:{port}/");
    if let Some(ip) = lan_ip() {
        println!("athenaeum on http://{ip}:{port}/");
    }
    axum::serve(listener, app::router())
        .with_graceful_shutdown(stopping())
        .await?;
    match backups::stop(&db, &copies) {
        Ok(()) => println!("athenaeum stopped, latest copy in {}", copies.display()),
        Err(error) => eprintln!("could not copy the database on stop: {error}"),
    }
    Ok(())
}

/// Docker stops a container with SIGTERM and waits before SIGKILL, so the copy on stop fits in that window.
#[cfg(unix)]
async fn stopping() {
    use tokio::signal::unix::{signal, SignalKind};
    let Ok(mut term) = signal(SignalKind::terminate()) else { return };
    let Ok(mut int) = signal(SignalKind::interrupt()) else { return };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
}

#[cfg(not(unix))]
async fn stopping() {
    let _ = tokio::signal::ctrl_c().await;
}

/// The address this host reaches the network with. Connecting a UDP socket sends no packet.
fn lan_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}
