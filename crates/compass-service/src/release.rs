pub const REPOSITORY_URL: &str = "https://github.com/Darkim2004/Compass";

pub const FEED_URL: &str =
    "https://github.com/Darkim2004/Compass/releases/latest/download/latest.json";

pub const FEED_VARIABLE: &str = "COMPASS_UPDATE_FEED";

pub fn feed_url() -> String {
    std::env::var(FEED_VARIABLE)
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| FEED_URL.to_owned())
}

pub fn release_page(version: &str) -> String {
    format!(
        "{REPOSITORY_URL}/releases/tag/v{}",
        version.trim_start_matches('v')
    )
}

#[cfg(test)]
mod tests;
