use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);

pub fn get(url: &str, most_bytes: usize) -> Result<String, String> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Fails only when another thread installed one first, which is as good.
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    tauri::async_runtime::block_on(fetch(url, most_bytes)).map_err(|error| format!("{error:#}"))
}

async fn fetch(url: &str, most_bytes: usize) -> anyhow::Result<String> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("Compass/", env!("CARGO_PKG_VERSION")))
        .timeout(TIMEOUT)
        .https_only(true)
        .build()?;
    let mut response = client.get(url).send().await?.error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > most_bytes {
            anyhow::bail!("the answer is larger than {most_bytes} bytes");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8(body)?)
}
