use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::hops::PUBLIC;
use super::ping::ping;
use crate::state::{self, stats, SpeedLatency, SpeedResult};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Provider {
    pub name: &'static str,
    pub download_url: &'static str,
    pub upload_url: Option<&'static str>,
}

pub const PROVIDERS: [Provider; 4] = [
    Provider {
        name: "cloudflare",
        download_url: "https://speed.cloudflare.com/__down?bytes=5000000",
        upload_url: Some("https://speed.cloudflare.com/__up"),
    },
    Provider {
        name: "clouvider-nyc",
        download_url: "https://nyc.speedtest.clouvider.net/backend/garbage.php?ckSize=100",
        upload_url: Some("https://nyc.speedtest.clouvider.net/backend/empty.php"),
    },
    Provider {
        name: "sharktech-chicago",
        download_url: "https://chispeed.sharktech.net/backend/garbage.php?ckSize=100",
        upload_url: Some("https://chispeed.sharktech.net/backend/empty.php"),
    },
    Provider {
        name: "hetzner-ashburn",
        download_url: "https://ash-speed.hetzner.com/100MB.bin",
        upload_url: None,
    },
];
const UPLOAD_CHUNK: usize = 1_000_000;
const STREAMS: usize = 4;
pub const IDLE: Duration = Duration::from_secs(5);
pub const DOWNLOAD: Duration = Duration::from_secs(10);
pub const COOLDOWN: Duration = Duration::from_secs(2);
pub const UPLOAD: Duration = Duration::from_secs(10);
const PROBE_INTERVAL: Duration = Duration::from_millis(100);
const PING_TIMEOUT: Duration = Duration::from_secs(1);
const RTT_HISTORY: usize = 600;

// Upper bounds of the added latency under load, from the bufferbloat grading scale
const GRADES: [(f64, &str); 5] = [
    (5.0, "A+"),
    (30.0, "A"),
    (60.0, "B"),
    (200.0, "C"),
    (400.0, "D"),
];

pub fn grade(delta_ms: f64) -> &'static str {
    GRADES
        .iter()
        .find(|(limit, _)| delta_ms < *limit)
        .map_or("F", |(_, grade)| grade)
}

// Grades not in GRADES, like F, are the worst
pub fn worst_grade<'a>(grades: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    grades.into_iter().max_by_key(|grade| {
        GRADES
            .iter()
            .position(|(_, known)| known == grade)
            .unwrap_or(GRADES.len())
    })
}

pub fn providers() -> Vec<Provider> {
    let mut providers = PROVIDERS.to_vec();
    if let Some(url) = crate::cli::args().speed_url.as_deref() {
        providers.push(Provider {
            name: "custom",
            download_url: url,
            upload_url: None,
        });
    }
    providers
}

pub fn select(names: &[String], providers: &[Provider]) -> anyhow::Result<Vec<Provider>> {
    if names.is_empty() {
        // --speed-url alone keeps testing that URL
        let default = providers
            .iter()
            .find(|provider| provider.name == "custom")
            .unwrap_or(&providers[0]);
        return Ok(vec![*default]);
    }
    if names.iter().any(|name| name == "all") {
        return Ok(providers.to_vec());
    }
    names
        .iter()
        .map(|name| {
            providers
                .iter()
                .find(|provider| provider.name == name)
                .copied()
                .ok_or_else(|| {
                    let valid: Vec<&str> = providers.iter().map(|provider| provider.name).collect();
                    anyhow::anyhow!(
                        "unknown speed provider {name}, valid: all, {}",
                        valid.join(", ")
                    )
                })
        })
        .collect()
}

fn mbps(bytes: u64, duration: Duration) -> f64 {
    bytes as f64 * 8.0 / duration.as_secs_f64().max(0.001) / 1_000_000.0
}

type LastError = Arc<Mutex<Option<String>>>;

// Server errors, like 429 for one connection too many, end the stream,
// connection errors are retried
fn failed(failure: reqwest::Error, error: &LastError) -> bool {
    let status = failure.is_status();
    *error.lock().expect("speed error lock poisoned") = Some(failure.without_url().to_string());
    status
}

async fn download(
    client: reqwest::Client,
    url: &'static str,
    bytes: Arc<AtomicU64>,
    error: LastError,
) {
    loop {
        let response = client.get(url).send().await;
        let mut response = match response.and_then(|response| response.error_for_status()) {
            Ok(response) => response,
            Err(failure) => {
                if failed(failure, &error) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        while let Ok(Some(chunk)) = response.chunk().await {
            bytes.fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
    }
}

async fn upload(
    client: reqwest::Client,
    url: &'static str,
    bytes: Arc<AtomicU64>,
    error: LastError,
) {
    let body = vec![0u8; UPLOAD_CHUNK];
    loop {
        // ponytail: bytes count when a whole chunk is accepted, 1 MB granularity
        let response = client.post(url).body(body.clone()).send().await;
        match response.and_then(|response| response.error_for_status()) {
            Ok(_) => {
                bytes.fetch_add(UPLOAD_CHUNK as u64, Ordering::Relaxed);
            }
            Err(failure) => {
                if failed(failure, &error) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

// Returns the throughput, or why nothing was moved, start is when the provider test began
async fn transfer(
    url: &'static str,
    is_download: bool,
    duration: Duration,
    client: &reqwest::Client,
    start: Instant,
) -> Result<f64, String> {
    let bytes = Arc::new(AtomicU64::new(0));
    let error = LastError::default();
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..STREAMS {
        let (client, bytes, error) = (client.clone(), bytes.clone(), error.clone());
        if is_download {
            tasks.spawn(download(client, url, bytes, error));
        } else {
            tasks.spawn(upload(client, url, bytes, error));
        }
    }
    let begin = Instant::now();
    let mut last = (begin, 0);
    while begin.elapsed() < duration {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now = (Instant::now(), bytes.load(Ordering::Relaxed));
        let live = mbps(now.1 - last.1, now.0 - last.0);
        let point = (start.elapsed().as_secs_f64(), live);
        state::with(|state| {
            state.speed.live_mbps = live;
            if is_download {
                state.speed.download_live.push(point);
            } else {
                state.speed.upload_live.push(point);
            }
        });
        last = now;
    }
    tasks.abort_all();
    let total = bytes.load(Ordering::Relaxed);
    if total > 0 {
        return Ok(mbps(total, begin.elapsed()));
    }
    let error = error.lock().expect("speed error lock poisoned").take();
    Err(error.unwrap_or("no data".into()))
}

fn set_stage(stage: &AtomicUsize, index: usize, name: &str, length: Duration) {
    stage.store(index, Ordering::Relaxed);
    state::with(|state| {
        state.speed.stage = name.to_string();
        state.speed.stage_started = Some(Instant::now());
        state.speed.stage_length = length;
        state.speed.live_mbps = 0.0;
    });
}

async fn measure(
    client: reqwest::Client,
    targets: Vec<(String, IpAddr)>,
    provider: Provider,
) -> SpeedResult {
    let start = Instant::now();
    state::with(|state| {
        state.speed.download_live.clear();
        state.speed.upload_live.clear();
        state.speed.rtt_live = targets
            .iter()
            .map(|(name, _)| (name.clone(), Vec::new()))
            .collect();
        state.speed.latency.clear();
    });

    let stage = Arc::new(AtomicUsize::new(0));
    let samples = Arc::new(Mutex::new(Vec::<(usize, usize, Option<f64>)>::new()));
    let sampler = {
        let (stage, samples, targets) = (stage.clone(), samples.clone(), targets.clone());
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(PROBE_INTERVAL);
            loop {
                interval.tick().await;
                let current = stage.load(Ordering::Relaxed);
                for (index, (_, ip)) in targets.iter().enumerate() {
                    let (samples, ip) = (samples.clone(), *ip);
                    tokio::spawn(async move {
                        let rtt = ping(ip, PING_TIMEOUT).await;
                        samples
                            .lock()
                            .expect("speed samples lock poisoned")
                            .push((current, index, rtt));
                        // Lost pings are gaps in the chart
                        let Some(rtt) = rtt else {
                            return;
                        };
                        state::with(|state| {
                            let Some((_, live)) = state.speed.rtt_live.get_mut(index) else {
                                return;
                            };
                            live.push((start.elapsed().as_secs_f64(), rtt));
                            if live.len() > RTT_HISTORY {
                                live.remove(0);
                            }
                        });
                    });
                }
            }
        })
    };

    let mut result = SpeedResult {
        provider: provider.name.to_string(),
        ..Default::default()
    };
    set_stage(&stage, 0, "Idle baseline", IDLE);
    tokio::time::sleep(IDLE).await;
    set_stage(&stage, 1, "Download", DOWNLOAD);
    match transfer(provider.download_url, true, DOWNLOAD, &client, start).await {
        Ok(download_mbps) => result.download_mbps = Some(download_mbps),
        Err(error) => {
            sampler.abort();
            result.status = format!("failed: download, {error}");
            return result;
        }
    }
    if let Some(url) = provider.upload_url {
        set_stage(&stage, 2, "Cooldown", COOLDOWN);
        tokio::time::sleep(COOLDOWN).await;
        set_stage(&stage, 3, "Upload", UPLOAD);
        match transfer(url, false, UPLOAD, &client, start).await {
            Ok(upload_mbps) => result.upload_mbps = Some(upload_mbps),
            Err(error) => result.status = format!("failed: upload, {error}"),
        }
    }
    sampler.abort();

    let samples = samples.lock().expect("speed samples lock poisoned").clone();
    let pick = |stage: usize, target: usize| -> Vec<Option<f64>> {
        samples
            .iter()
            .filter(|(sample_stage, sample_target, _)| {
                *sample_stage == stage && *sample_target == target
            })
            .map(|(_, _, rtt)| *rtt)
            .collect()
    };
    let latency: Vec<SpeedLatency> = targets
        .iter()
        .enumerate()
        .map(|(index, (name, _))| SpeedLatency {
            target: name.clone(),
            idle: stats(&pick(0, index)),
            download: stats(&pick(1, index)),
            upload: stats(&pick(3, index)),
        })
        .collect();
    let worst = |loaded: fn(&SpeedLatency) -> Option<f64>| {
        latency.iter().filter_map(loaded).reduce(f64::max)
    };
    let worst_delta = |loaded: fn(&SpeedLatency) -> Option<f64>| {
        latency
            .iter()
            .filter_map(|entry| Some(loaded(entry)? - entry.idle.p50_ms?))
            .reduce(f64::max)
    };
    result.idle_ms = worst(|entry| entry.idle.p50_ms);
    result.download_ms = worst(|entry| entry.download.p50_ms);
    result.upload_ms = worst(|entry| entry.upload.p50_ms);
    result.grade_download =
        worst_delta(|entry| entry.download.p50_ms).map(|delta| grade(delta).into());
    result.grade_upload = worst_delta(|entry| entry.upload.p50_ms).map(|delta| grade(delta).into());
    if result.status.is_empty() {
        result.status = if provider.upload_url.is_some() {
            "done"
        } else {
            "download only"
        }
        .into();
    }
    state::with(|state| state.speed.latency = latency);
    result
}

pub async fn run(providers: Vec<Provider>) {
    let already_running = state::with(|state| {
        let running = state.speed.running;
        if !running {
            state.speed = state::Speed {
                running: true,
                results: providers
                    .iter()
                    .map(|provider| SpeedResult {
                        provider: provider.name.to_string(),
                        status: "queued".into(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
        }
        running
    });
    if already_running {
        return;
    }
    let client = reqwest::Client::builder()
        .user_agent(concat!("netcheck/", env!("CARGO_PKG_VERSION")))
        .build();
    let Ok(client) = client else {
        state::with(|state| {
            state.speed.running = false;
            state.speed.stage = "failed to create HTTP client".into();
        });
        return;
    };

    let gateway = state::with(|state| state.link.gateway.clone());
    let mut targets: Vec<(String, IpAddr)> = gateway
        .and_then(|gateway| gateway.parse().ok())
        .map(|gateway| vec![("gateway".to_string(), gateway)])
        .unwrap_or_default();
    targets.push((PUBLIC[0].0.to_string(), PUBLIC[0].1.into()));

    for (index, provider) in providers.into_iter().enumerate() {
        state::with(|state| {
            state.speed.current = index;
            state.speed.results[index].status = "running".into();
        });
        // A panic in one provider ends as a failed row and the next one still runs
        let result = tokio::spawn(measure(client.clone(), targets.clone(), provider))
            .await
            .unwrap_or_else(|error| SpeedResult {
                provider: provider.name.to_string(),
                status: format!("failed: {error}"),
                ..Default::default()
            });
        state::with(|state| state.speed.results[index] = result);
    }
    state::with(|state| {
        state.speed.running = false;
        state.speed.stage = "Done".into();
        state.speed.stage_started = None;
        state.speed.live_mbps = 0.0;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bufferbloat_grades() {
        assert_eq!(grade(0.0), "A+");
        assert_eq!(grade(4.9), "A+");
        assert_eq!(grade(5.0), "A");
        assert_eq!(grade(29.9), "A");
        assert_eq!(grade(30.0), "B");
        assert_eq!(grade(59.0), "B");
        assert_eq!(grade(199.0), "C");
        assert_eq!(grade(399.0), "D");
        assert_eq!(grade(400.0), "F");
        assert_eq!(grade(-3.0), "A+");
    }

    #[test]
    fn provider_list() {
        for (index, provider) in PROVIDERS.iter().enumerate() {
            assert!(PROVIDERS[index + 1..]
                .iter()
                .all(|other| other.name != provider.name));
            assert!(provider.download_url.starts_with("https://"));
            assert!(provider
                .upload_url
                .is_none_or(|url| url.starts_with("https://")));
            assert_eq!(
                provider.upload_url.is_none(),
                provider.name == "hetzner-ashburn"
            );
        }
    }

    #[test]
    fn provider_selection() {
        let mut providers = PROVIDERS.to_vec();
        providers.push(Provider {
            name: "custom",
            download_url: "https://example.com/file",
            upload_url: None,
        });
        let names =
            |list: &[&str]| -> Vec<String> { list.iter().map(|name| name.to_string()).collect() };
        assert_eq!(select(&names(&["all"]), &providers).unwrap(), providers);
        assert_eq!(select(&[], &PROVIDERS).unwrap(), [PROVIDERS[0]]);
        assert_eq!(select(&[], &providers).unwrap(), [providers[4]]);
        let picked = select(&names(&["custom", "cloudflare"]), &providers).unwrap();
        assert_eq!(picked, [providers[4], providers[0]]);
        let error = select(&names(&["nope"]), &providers).unwrap_err();
        assert_eq!(
            error.to_string(),
            "unknown speed provider nope, valid: all, cloudflare, clouvider-nyc, sharktech-chicago, hetzner-ashburn, custom"
        );
    }

    #[test]
    fn worst_of_grades() {
        assert_eq!(worst_grade(["A", "C", "A+"]), Some("C"));
        assert_eq!(worst_grade(["B", "F", "D"]), Some("F"));
        assert_eq!(worst_grade([]), None);
    }

    #[test]
    fn throughput() {
        assert_eq!(mbps(1_250_000, Duration::from_secs(1)), 10.0);
    }
}
