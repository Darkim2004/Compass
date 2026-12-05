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
