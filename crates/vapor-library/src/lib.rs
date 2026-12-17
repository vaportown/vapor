// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pure identity rules for saved web addresses. Finding the same key does not
//! authorize a fetch, add an alias reported by a page, or make an item visible.

pub mod capture;
pub mod chunks;
pub mod extract;
mod providers;
pub mod references;
use url::{Host, Url};

const MAX_ADDRESS_BYTES: usize = 2048;

/// An address for lookup. The canonical URL keeps the order and encoding of
/// non-tracking query fields. An address naming a known work also has a provider id.
#[derive(Clone, PartialEq, Eq)]
pub struct SavedAddress {
    canonical: Url,
    provider: Option<String>,
}

impl SavedAddress {
    /// Parse once using WHATWG host and path rules. Accept only absolute HTTP(S) URLs.
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() > MAX_ADDRESS_BYTES {
            return None;
        }
        Self::from_url(Url::parse(text).ok()?)
    }

    /// Take an already parsed address, for example after checking whether it may be saved.
    /// The returned canonical URL identifies the item. Fetches must use the independently
    /// checked original address, whose host may differ from the key.
    // spec[impl library.item.canonical-key]
    pub fn from_url(mut address: Url) -> Option<Self> {
        if address.as_str().len() > MAX_ADDRESS_BYTES
            || !matches!(address.scheme(), "https" | "http")
            || !address.has_host()
        {
            return None;
        }
        // Recognize only addresses on the provider's actual hosts. Removing www
        // for a person's lookup key does not give another site provider authority.
        let provider = providers::identifier(&address);
        address.set_password(None).ok()?;
        address.set_username("").ok()?;
        if let Some(Host::Domain(host)) = address.host() {
            // Keep nested www labels literal. Normalization must be idempotent and
            // an address with two such labels can be a distinct site.
            if let Some(bare) = host.strip_prefix("www.")
                && !bare.is_empty()
                && !bare.starts_with("www.")
            {
                let bare = bare.to_owned();
                address.set_host(Some(&bare)).ok()?;
            }
        }
        if let Some(query) = address.query() {
            let mut kept = None::<String>;
            for field in query.split('&') {
                let key = field.split_once('=').map_or(field, |(key, _)| key);
                let name = percent_encoding::percent_decode_str(key).decode_utf8_lossy();
                if !tracking_key(&name) {
                    if let Some(query) = kept.as_mut() {
                        query.push('&');
                    }
                    kept.get_or_insert_with(String::new).push_str(field);
                }
            }
            address.set_query(kept.as_deref());
        }
        if address
            .fragment()
            .is_some_and(|f| !(f.starts_with('/') || f.starts_with('!')))
        {
            address.set_fragment(None);
        }
        Some(Self {
            canonical: address,
            provider,
        })
    }

    pub fn canonical_url(&self) -> &Url {
        &self.canonical
    }
    pub fn provider_id(&self) -> Option<&str> {
        self.provider.as_deref()
    }
    pub fn key(&self) -> &str {
        self.provider.as_deref().unwrap_or(self.canonical.as_str())
    }
}

fn tracking_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.starts_with("utm_")
        || matches!(
            key.as_str(),
            "fbclid"
                | "gclid"
                | "dclid"
                | "msclkid"
                | "mc_cid"
                | "mc_eid"
                | "igshid"
                | "ref_src"
                | "_hsenc"
                | "_hsmi"
                | "mkt_tok"
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn key(input: &str) -> String {
        SavedAddress::parse(input).unwrap().key().to_owned()
    }

    #[test]
    // spec[verify library.item.canonical-key]
    fn canonical_key_keeps_query_order_and_escapes_and_discards_only_tracking() {
        let a=SavedAddress::parse("HTTPS://reader:fixture@www.example.org:443/one/../two?x=%2F&%75tm_source=ignored&x=+&flag&GCLID=t#chapter").unwrap();
        assert_eq!(a.key(), "https://example.org/two?x=%2F&x=+&flag");
        assert_eq!(a.provider_id(), None);
        assert_eq!(
            key("https://example.org/?utm_term=a#!toc"),
            "https://example.org/#!toc"
        );
        assert_eq!(
            key("https://example.org/#/article/3"),
            "https://example.org/#/article/3"
        );
        assert_ne!(
            key("https://example.org/?a=b&c=d"),
            key("https://example.org/?c=d&a=b")
        );
        assert_ne!(
            key("https://example.org:8443/"),
            key("https://example.org/")
        );
        for s in [
            "mailto:reader@example.org",
            "file:///fixture",
            "vapor://session/id",
            "/only-a-path",
            "",
        ] {
            assert!(SavedAddress::parse(s).is_none());
        }
    }

    #[test]
    fn retains_doi_suffix_slash_and_refuses_oversize_input_before_normalizing() {
        assert_eq!(key("https://doi.org/10.1000/rock/"), "doi:10.1000/rock/");
        assert_ne!(
            key("https://doi.org/10.1000/rock/"),
            key("https://doi.org/10.1000/rock")
        );
        assert_eq!(key("https://doi.org/10.1000/rock%2F"), "doi:10.1000/rock/");
        let prefix = "https://example.org/?utm_source=";
        let accepted = format!("{prefix}{}", "a".repeat(2048 - prefix.len()));
        assert_eq!(key(&accepted), "https://example.org/");
        let over = format!("{accepted}b");
        assert!(SavedAddress::parse(&over).is_none());
        assert!(SavedAddress::from_url(Url::parse(&over).unwrap()).is_none());
    }

    #[test]
    // spec[verify library.item.provider-id]
    fn supported_addresses_name_the_same_work() {
        for (expected, forms) in [
            (
                "arxiv:2410.13070",
                &[
                    "https://arxiv.org/abs/2410.13070v2",
                    "https://arxiv.org/pdf/2410.13070.pdf",
                    "https://arxiv.org/html/2410.13070v10",
                ][..],
            ),
            (
                "arxiv:hep-th/9901001",
                &["https://arxiv.org/abs/hep-th/9901001v2"][..],
            ),
            (
                "doi:10.1000/letters.a",
                &[
                    "https://doi.org/10.1000/Letters.A",
                    "https://dx.doi.org/10.1000/LETTERS.A",
                    "https://doi.org/10.1000%2fLetter%73.A",
                ][..],
            ),
            (
                "youtube:aB1_cD2-ef3",
                &[
                    "https://www.youtube.com/watch?z=2&v=aB1_cD2-ef3",
                    "https://youtu.be/aB1_cD2-ef3",
                    "https://youtube.com/shorts/aB1_cD2-ef3",
                    "https://youtube.com/embed/aB1_cD2-ef3",
                ][..],
            ),
            (
                "x:status/121",
                &[
                    "https://x.com/Example/status/121",
                    "https://twitter.com/Example/status/121",
                ][..],
            ),
            (
                "hn:123",
                &["https://news.ycombinator.com/item?id=123&ref=archive"][..],
            ),
            (
                "gh:example/repo/pull/12",
                &["https://github.com/Example/Repo/pull/12"][..],
            ),
            (
                "gh:example/repo/discussions/6",
                &["https://github.com/Example/Repo/discussions/6"][..],
            ),
        ] {
            for form in forms {
                let address = SavedAddress::parse(form).unwrap();
                assert_eq!(address.provider_id(), Some(expected), "{form}");
                assert_eq!(address.key(), expected);
            }
        }
    }

    #[test]
    fn unknown_hosts_ports_or_ambiguous_work_ids_keep_the_web_key() {
        for address in [
            "https://youtube.com.example.org/watch?v=aB1_cD2-ef3",
            "https://youtube.com:8123/watch?v=aB1_cD2-ef3",
            "https://youtube.com/watch?v=aB1_cD2-ef3&v=11111111111",
            "https://arxiv.org/abs/9999.11111",
            "https://arxiv.org/html/2412.12345vX",
            "https://doi.org/10.notdigits/paper",
            "https://example.org/10.1000/paper",
            "https://github.com/Example/Repo/pull/12/files",
            "https://news.ycombinator.com/item?id=a",
        ] {
            assert!(
                SavedAddress::parse(address)
                    .unwrap()
                    .provider_id()
                    .is_none(),
                "{address}"
            );
        }
        for equivalent in ["http://127.1", "http://0177.0.0.1", "http://2130706433"] {
            assert_eq!(key(equivalent), "http://127.0.0.1/");
        }
    }

    proptest! {
        #[test]
        fn normalizing_a_web_key_twice_preserves_the_bytes(path in ".{0,45}", query in ".{0,45}") {
            // A known generic host keeps the generated examples in the web-URL namespace.
            let mut input=Url::parse("https://www.example.org/").unwrap();
            input.set_path(&path); input.set_query(Some(&query));
            let first=key(input.as_str());
            prop_assert_eq!(key(&first),first);
        }
    }
}
