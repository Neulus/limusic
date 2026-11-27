//! `limusic-translation-cache` — self-hosted shared lyric-translation cache.
//!
//! Env: `PORT` (8787), `BIND` (0.0.0.0), `DB_PATH` (./translation-cache.sqlite), `WRITE_TOKEN`
//! (optional; POST then needs `Authorization: Bearer <token>`), `POST_PER_HOUR` (60 per client
//! IP; 0 = unlimited), `TRUST_PROXY` (`1` = client IP from `CF-Connecting-IP`/`X-Forwarded-For`),
//! `RUST_LOG` (info). Plain HTTP: put TLS in front (tunnel / reverse proxy).

use std::error::Error;
use std::net::{IpAddr, SocketAddr};

use tower_http::trace::TraceLayer;
use translation_cache::{router, Config, Store};

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> Result<T, String> {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => {
            v.trim().parse().map_err(|_| format!("invalid {name}: {v:?}"))
        }
        _ => Ok(default),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,tower_http=info".into()),
        )
        .init();

    let port: u16 = env_or("PORT", 8787)?;
    let bind: IpAddr = env_or("BIND", IpAddr::from([0, 0, 0, 0]))?;
    let db_path = std::env::var("DB_PATH")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| "./translation-cache.sqlite".to_owned());
    let config = Config {
        write_token: std::env::var("WRITE_TOKEN").ok().filter(|t| !t.is_empty()),
        post_per_hour: env_or("POST_PER_HOUR", 60)?,
        trust_proxy: std::env::var("TRUST_PROXY").is_ok_and(|v| v.trim() == "1"),
    };

    let store = Store::open(&db_path).map_err(|e| format!("opening {db_path}: {e}"))?;
    tracing::info!(
        db = %db_path,
        write_token = config.write_token.is_some(),
        post_per_hour = config.post_per_hour,
        trust_proxy = config.trust_proxy,
        "translation cache starting"
    );
    let app = router(store, config).layer(TraceLayer::new_for_http());

    let listener = tokio::net::TcpListener::bind(SocketAddr::new(bind, port)).await?;
    tracing::info!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    tracing::info!("shut down");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
}
