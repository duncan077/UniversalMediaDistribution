use adblock::{
    lists::{FilterSet, ParseOptions, RuleTypes},
    request::Request,
    Engine,
};
use std::sync::LazyLock;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(windows)]
pub mod windows;

pub const NETWORK_SEED: &str = include_str!("network.txt");
pub const COSMETIC_SEED: &str = include_str!("ad-slots.js");

static BASIC: LazyLock<Engine> = LazyLock::new(|| {
    let mut rules = FilterSet::new(false);
    rules.add_filter_list(
        NETWORK_SEED.to_owned(),
        ParseOptions {
            rule_types: RuleTypes::NetworkOnly,
            ..Default::default()
        },
    );
    Engine::new_with_filter_set(rules)
});

pub fn basic_blocked(address: &str, page: &str, kind: &str, method: &str) -> bool {
    Request::new(address, page, kind, method)
        .is_ok_and(|request| BASIC.check_network_request(&request).should_block())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_olympus_ad_script_without_blocking_catalog_requests() {
        let script = "https://vc.paridaecockles.com/loader.js";
        let olympus = "https://olympusxyz.com/series";
        assert!(basic_blocked(script, olympus, "script", "GET"));
        assert!(!basic_blocked(
            script,
            "https://example.org/",
            "script",
            "GET"
        ));
        assert!(!basic_blocked(
            "https://olympusxyz.com/api/series/list",
            olympus,
            "xmlhttprequest",
            "GET"
        ));
    }

    #[test]
    fn blocks_bundled_ad_hosts_and_allows_catalog_resources() {
        let page = "https://catalog.example/titles?page=2";
        assert!(basic_blocked(
            "https://ads.doubleclick.net/banner.js",
            page,
            "script",
            "GET"
        ));
        assert!(!basic_blocked(
            "https://catalog.example/api/titles",
            page,
            "xmlhttprequest",
            "GET"
        ));
        assert!(!basic_blocked(
            "https://images.example/title.jpg",
            page,
            "image",
            "GET"
        ));
        assert!(!basic_blocked(
            "https://challenges.cloudflare.com/widget.js",
            page,
            "script",
            "GET"
        ));
    }
}
