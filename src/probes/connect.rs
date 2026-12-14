use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio_rustls::rustls::{pki_types::ServerName, ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

use super::elapsed_ms;
use crate::state::{self, Group};

const ENDPOINTS: [&str; 3] = ["speed.cloudflare.com", "www.google.com", "github.com"];
pub const STALL_MS: f64 = 1000.0;
const TIMEOUT: Duration = Duration::from_secs(5);
const INTERVAL: Duration = Duration::from_secs(10);

pub fn tls() -> TlsConnector {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    let config = CONFIG.get_or_init(|| {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        // Same provider reqwest 0.12 builds with, avoids pulling aws-lc in as well
        #[allow(deprecated)]
        let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        Arc::new(
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("ring supports the default TLS versions")
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    });
    TlsConnector::from(config.clone())
}

async fn probe(host: &'static str) {
    let label = format!("{host}:443");
    let address = tokio::net::lookup_host((host, 443))
        .await
        .ok()
        .and_then(|mut addresses| addresses.find(|address| address.is_ipv4()));
    let Some(address) = address else {
        state::anomaly(format!("failed to resolve {host}"));
        for kind in ["tcp", "tls", "ttfb"] {
            state::record(Group::Connect, host, &label, kind, None);
        }
        return;
    };
    let start = Instant::now();
    let stream = tokio::time::timeout(TIMEOUT, TcpStream::connect(address))
        .await
        .ok()
        .and_then(Result::ok);
    let tcp_ms = stream.as_ref().map(|_| elapsed_ms(start));
    state::record(Group::Connect, host, &label, "tcp", tcp_ms);
    match tcp_ms {
        Some(ms) if ms > STALL_MS => {
            state::anomaly(format!("TCP connect stall to {host}: {ms:.0} ms"))
        }
        None => state::anomaly(format!("TCP connect to {host} failed")),
        _ => {}
    }

    let tls_ms = match (stream, ServerName::try_from(host)) {
        (Some(stream), Ok(name)) => {
            let start = Instant::now();
            tokio::time::timeout(TIMEOUT, tls().connect(name, stream))
                .await
                .ok()
                .and_then(Result::ok)
                .map(|_| elapsed_ms(start))
        }
        _ => None,
    };
    state::record(Group::Connect, host, &label, "tls", tls_ms);

    // Fresh client every time so nothing is reused from a previous round
    let client = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .pool_max_idle_per_host(0)
        .build();
    let start = Instant::now();
    let ttfb_ms = match client {
        Ok(client) => client
            .get(format!("https://{host}/"))
            .send()
            .await
            .ok()
            .map(|_| elapsed_ms(start)),
        Err(_) => None,
    };
    state::record(Group::Connect, host, &label, "ttfb", ttfb_ms);
}

pub async fn round() {
    let mut tasks = tokio::task::JoinSet::new();
    for host in ENDPOINTS {
        for kind in ["tcp", "tls", "ttfb"] {
            state::register(Group::Connect, host, &format!("{host}:443"), kind);
        }
        tasks.spawn(probe(host));
    }
    tasks.join_all().await;
}

pub async fn run() {
    loop {
        if state::probing() {
            round().await;
        }
        tokio::time::sleep(INTERVAL).await;
    }
}
