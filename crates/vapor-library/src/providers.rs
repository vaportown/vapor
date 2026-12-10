// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use url::Url;

#[derive(Clone, Copy)]
enum Provider {
    Arxiv,
    Doi,
    Youtube,
    ShortYoutube,
    Status,
    News,
    GitHub,
}
const HOSTS: &[(&str, Provider)] = &[
    ("arxiv.org", Provider::Arxiv),
    ("doi.org", Provider::Doi),
    ("dx.doi.org", Provider::Doi),
    ("youtube.com", Provider::Youtube),
    ("m.youtube.com", Provider::Youtube),
    ("youtu.be", Provider::ShortYoutube),
    ("x.com", Provider::Status),
    ("twitter.com", Provider::Status),
    ("news.ycombinator.com", Provider::News),
    ("github.com", Provider::GitHub),
];

// spec[impl library.item.provider-id]
pub(super) fn identifier(url: &Url) -> Option<String> {
    if url.port().is_some() {
        return None;
    }
    let host = url.domain()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    let (_, provider) = HOSTS.iter().find(|(h, _)| *h == host)?;
    let original_path = url.path().strip_prefix('/')?;
    let path = original_path.trim_end_matches('/');
    match provider {
        Provider::Arxiv => arxiv(path),
        Provider::Doi => doi(original_path),
        Provider::Youtube | Provider::ShortYoutube => {
            let id = match (provider, path.split_once('/')) {
                (Provider::ShortYoutube, None) => path.to_owned(),
                (Provider::Youtube, None) if path == "watch" => single_query(url, "v")?,
                (Provider::Youtube, Some(("shorts" | "embed", id))) => id.to_owned(),
                _ => return None,
            };
            (id.len() == 11
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')))
            .then(|| format!("youtube:{id}"))
        }
        Provider::Status => {
            let mut parts = path.split('/');
            let (owner, kind, id) = (parts.next()?, parts.next()?, parts.next()?);
            (!owner.is_empty() && kind == "status" && digits(id) && parts.next().is_none())
                .then(|| format!("x:status/{id}"))
        }
        Provider::News => {
            if path != "item" {
                return None;
            }
            let id = single_query(url, "id")?;
            digits(&id).then(|| format!("hn:{id}"))
        }
        Provider::GitHub => {
            let mut parts = path.split('/');
            let (owner, repo, kind, id) =
                (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
            if !matches!(kind, "issues" | "pull" | "discussions")
                || !digits(id)
                || parts.next().is_some()
            {
                return None;
            }
            let valid = |s: &str| {
                !s.is_empty()
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
            };
            (valid(owner) && valid(repo)).then(|| {
                format!(
                    "gh:{}/{}/{kind}/{id}",
                    owner.to_ascii_lowercase(),
                    repo.to_ascii_lowercase()
                )
            })
        }
    }
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn single_query(url: &Url, name: &str) -> Option<String> {
    let mut values = url.query_pairs().filter(|(k, _)| k == name);
    let value = values.next()?.1;
    values.next().is_none().then(|| value.into_owned())
}

fn arxiv(path: &str) -> Option<String> {
    let (view, id) = path.split_once('/')?;
    if !matches!(view, "abs" | "pdf" | "html") {
        return None;
    }
    let id = if view == "pdf" {
        id.strip_suffix(".pdf").unwrap_or(id)
    } else {
        id
    };
    let id = id
        .rsplit_once('v')
        .filter(|(_, v)| digits(v) && !v.starts_with('0'))
        .map_or(id, |(id, _)| id);
    let month = |s: &str| {
        s.len() == 4
            && digits(s)
            && matches!(
                &s[2..],
                "01" | "02" | "03" | "04" | "05" | "06" | "07" | "08" | "09" | "10" | "11" | "12"
            )
    };
    let valid = if let Some((archive, n)) = id.split_once('/') {
        !archive.is_empty()
            && archive
                .bytes()
                .all(|c| c.is_ascii_alphabetic() || matches!(c, b'-' | b'.'))
            && n.len() == 7
            && digits(n)
            && month(&n[..4])
    } else {
        id.split_once('.')
            .is_some_and(|(m, n)| month(m) && matches!(n.len(), 4 | 5) && digits(n))
    };
    valid.then(|| format!("arxiv:{id}"))
}

fn doi(path: &str) -> Option<String> {
    let decoded = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .ok()?;
    let (registrant, suffix) = decoded.strip_prefix("10.")?.split_once('/')?;
    if !(4..=9).contains(&registrant.len())
        || !digits(registrant)
        || suffix.is_empty()
        || suffix.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    Some(format!("doi:{}", decoded.to_ascii_lowercase()))
}
