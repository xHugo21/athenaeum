use athenaeum::{app, config, lifespan};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    lifespan::run(&config::db_path())?;
    let port: u16 = std::env::var("ATHENAEUM_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8000);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    axum::serve(listener, app::router()).await?;
    Ok(())
}
