//! Where Compass's releases are published: the update feed the launcher and
//! the CLI read, and the page a user downloads a release from. The feed's
//! URL is built into every installed copy, so it can never move.

/// The public repository whose GitHub Releases carry the setup programs.
pub const REPOSITORY_URL: &str = "https://github.com/Darkim2004/Compass";

/// The update feed: the `latest.json` attached to the newest release that is
/// not a pre-release (`release.yml` writes it). It names the version, the
/// setup's URL and its updater signature.
pub const FEED_URL: &str =
    "https://github.com/Darkim2004/Compass/releases/latest/download/latest.json";

/// Set to a URL to read another feed: for testing an upgrade against a feed
/// of test builds. It changes only where the feed is read; the setup it names
/// must still carry an updater signature made with the key built into the
/// launcher, for a version newer than the running one.
pub const FEED_VARIABLE: &str = "COMPASS_UPDATE_FEED";

/// The feed to read: `FEED_VARIABLE` when set, else `FEED_URL`.
pub fn feed_url() -> String {
    std::env::var(FEED_VARIABLE)
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| FEED_URL.to_owned())
}

/// The page of the release `version`, where its setup program is
/// downloaded by hand.
pub fn release_page(version: &str) -> String {
    format!(
        "{REPOSITORY_URL}/releases/tag/v{}",
        version.trim_start_matches('v')
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_feed_is_the_latest_release_of_the_repository() {
        assert_eq!(
            FEED_URL,
            format!("{REPOSITORY_URL}/releases/latest/download/latest.json")
        );
        assert_eq!(
            release_page("1.2.3"),
            "https://github.com/Darkim2004/Compass/releases/tag/v1.2.3"
        );
        assert_eq!(release_page("v1.2.3"), release_page("1.2.3"));
    }
}
