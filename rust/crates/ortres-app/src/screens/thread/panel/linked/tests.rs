use core::prelude::v1::test;

use serde_json::json;

use super::reference::{Link, resolve};
use super::strings;

fn link(number: u64, url: &str) -> Link {
    Link {
        host: "github.com".to_owned(),
        repository: "owner/name".to_owned(),
        number,
        url: url.to_owned(),
    }
}

#[test]
fn a_url_or_a_number_names_a_pull_request() {
    let identity = json!({"provider": "github", "canonicalKey": "github.com/owner/name",
        "owner": "owner", "name": "name"});
    let url = "https://github.com/owner/name/pull/7";
    assert_eq!(resolve(url, None), Some(Ok(link(7, url))));
    assert_eq!(resolve(" #7 ", Some(&identity)), Some(Ok(link(7, url))));
    assert_eq!(resolve("7", None), Some(Err(strings::NO_REPOSITORY)));
    assert_eq!(resolve("seven", Some(&identity)), None);
    assert_eq!(resolve("", Some(&identity)), None);
}
