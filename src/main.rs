use std::env;

use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt().init();

    let addr = env::var("SOVD_ADDR").unwrap_or_else(|_| "127.0.0.1:7690".into());
    let speed: f64 = env::var("SIM_SPEED").map_or(Ok(1.0), |s| s.parse())?;
    if !(0.0..=100.0).contains(&speed) {
        return Err("SIM_SPEED must be from 0 to 100".into());
    }

    let listener = TcpListener::bind(&addr).await?;
    let addr = listener.local_addr()?;
    println!("Dashboard: http://{addr}/ui");
    println!("SOVD API:  http://{addr}/sovd/v1");
    let options = sovd_prototype::Options {
        speed,
        adapter_url: env::var("CDA_URL").ok(),
    };
    sovd_prototype::serve(listener, options).await
}
