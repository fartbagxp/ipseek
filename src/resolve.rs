//! Shared resolution logic: turn a set of matching IP-range entries into a
//! layered answer that distinguishes a *service* running on top of the
//! *cloud provider / infrastructure* it is hosted on.
//!
//! A single IP can match several published ranges at once (e.g. a Stripe or
//! Datadog range that physically lives inside an AWS range). Rather than
//! collapsing that to one answer, we keep every distinct provider and order
//! them service-first, cloud-last so the layering is obvious.

use crate::db::StoredEntry;
use serde::Serialize;
use std::collections::HashMap;

/// Normalise a raw provider/file name (e.g. `azure-public.json`,
/// `grafana-hosted-alerts.txt`) into a short canonical token.
pub fn canonical_provider(name: &str) -> String {
    let mut s = name.to_lowercase();
    if s.ends_with(".json") {
        s = s.trim_end_matches(".json").to_string();
    }
    if s.ends_with(".txt") {
        s = s.trim_end_matches(".txt").to_string();
    }
    let mut tokens: Vec<&str> = s
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    let stopwords = [
        "ips",
        "ipv4",
        "ipv6",
        "v4",
        "v6",
        "ip",
        "iprange",
        "ip-range",
        "range",
        "ranges",
        "public",
        "hosted",
        "cdn",
        "api",
        "webhook",
        "prefixes",
        "prefix",
        "sip",
        "synthetics",
        "atlas",
        "relay",
        "private",
    ];
    while tokens.len() > 1 {
        let last = *tokens.last().unwrap();
        if stopwords.contains(&last) || last.starts_with("ipv") || last.starts_with("ips") {
            tokens.pop();
        } else {
            break;
        }
    }
    let joined = tokens.join("-");
    collapse_family(&joined)
}

/// Collapse the many per-cloud files of a single vendor into one provider name
/// (e.g. zscaler/zdx publish ~20 overlapping hub files). Keeps output legible
/// without losing the vendor.
fn collapse_family(name: &str) -> String {
    if name.contains("zscaler") || name.contains("zscloud") || name.starts_with("zdx") {
        return "zscaler".to_string();
    }
    // asn-PROVIDER-asNNNN → PROVIDER  (e.g. asn-alibaba-as37963 → alibaba)
    if let Some(rest) = name.strip_prefix("asn-") {
        let provider: String = rest
            .split('-')
            .filter(|t| !(t.starts_with("as") && t[2..].chars().all(|c| c.is_ascii_digit())))
            .collect::<Vec<_>>()
            .join("-");
        return if provider.is_empty() {
            rest.to_string()
        } else {
            provider
        };
    }
    // PROVIDER-asNNNN → PROVIDER  (e.g. hetzner-as24940 → hetzner)
    if let Some(pos) = name.rfind('-') {
        let tail = &name[pos + 1..];
        if tail.starts_with("as") && tail[2..].chars().all(|c| c.is_ascii_digit()) {
            return name[..pos].to_string();
        }
    }
    // m365-china / m365-usgov-* / m365-worldwide → m365
    if name.starts_with("m365") {
        return "m365".to_string();
    }
    name.to_string()
}

/// Whether a provider is underlying cloud infrastructure (IaaS) or a service
/// that typically runs on top of such infrastructure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Cloud,
    Service,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Cloud => "cloud",
            Kind::Service => "service",
        }
    }
}

/// Provider tokens that represent cloud / hosting infrastructure (IaaS).
/// Anything not listed here is treated as a service overlay.
const CLOUD_PROVIDERS: &[&str] = &[
    "aws",
    "amazon",
    "azure",
    "gcp",
    "google",
    "oracle",
    "oci",
    "digitalocean",
    "linode",
    "vultr",
    "hetzner",
    "ovh",
    "ibm",
    "alibaba",
    "tencent",
    "scaleway",
    "baidu",
    "huawei",
    "ionos",
    // Neoclouds: GPU-first AI clouds (see aas-cidr-ranges data/README.md).
    "coreweave",
    "crusoe",
    "nebius",
    "voltagepark",
    "tensorwave",
    "fluidstack",
    "nscale",
    "together",
    "core42",
    "humain",
];

/// Classify a *canonical* provider token as cloud infrastructure or a service.
pub fn classify(canonical: &str) -> Kind {
    let head = canonical.split('-').next().unwrap_or(canonical);
    if CLOUD_PROVIDERS.contains(&head) {
        Kind::Cloud
    } else {
        Kind::Service
    }
}

/// One layer of the answer: a single provider that claims the IP.
#[derive(Debug, Clone, Serialize)]
pub struct Layer {
    pub provider: String,
    pub kind: Kind,
    pub prefix: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// AI market segments, primary first (hyperscaler, neocloud,
    /// frontier-lab, intermediary, big-tech). Empty for unlabelled providers.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub metadata: HashMap<String, String>,
}

/// The full resolved answer for an IP.
#[derive(Debug, Clone, Serialize)]
pub struct Resolution {
    /// Layers ordered service-first (overlay) to cloud-last (infrastructure).
    pub layers: Vec<Layer>,
    /// One-line human readable summary, e.g. `stripe (service) on aws (cloud · us-east-1)`.
    pub summary: String,
}

impl Resolution {
    /// The most-specific / overlay layer, used for backward-compatible
    /// top-level `provider`/`region`/`service` fields.
    pub fn primary(&self) -> &Layer {
        &self.layers[0]
    }
}

/// Split the comma-joined `segments` metadata value out into its own list.
fn take_segments(mut metadata: HashMap<String, String>) -> (Vec<String>, HashMap<String, String>) {
    let segments = metadata
        .remove("segments")
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    (segments, metadata)
}

fn norm(v: Option<String>) -> Option<String> {
    match v {
        Some(s) if !s.is_empty() => Some(s),
        _ => None,
    }
}

/// Build a [`Resolution`] from every matching entry and its prefix length.
/// Returns `None` when there are no matches.
pub fn resolve(matches: Vec<(u8, StoredEntry)>) -> Option<Resolution> {
    if matches.is_empty() {
        return None;
    }

    // Collapse to one layer per provider, keeping the most specific prefix seen
    // for that provider.
    let mut by_provider: Vec<(u8, Layer)> = Vec::new();
    for (len, e) in matches {
        let provider = canonical_provider(&e.provider);
        let kind = classify(&provider);
        if let Some(slot) = by_provider.iter_mut().find(|(_, l)| l.provider == provider) {
            if len > slot.0 {
                slot.0 = len;
                slot.1.prefix = e.prefix.clone();
                slot.1.region = norm(e.region.clone());
                slot.1.service = norm(e.service.clone());
                let (segments, metadata) = take_segments(e.metadata.fields.clone());
                slot.1.segments = segments;
                slot.1.metadata = metadata;
            }
            continue;
        }
        let (segments, metadata) = take_segments(e.metadata.fields);
        by_provider.push((
            len,
            Layer {
                provider,
                kind,
                prefix: e.prefix,
                region: norm(e.region),
                service: norm(e.service),
                segments,
                metadata,
            },
        ));
    }

    // Order: services (overlay) before clouds (infrastructure); within each
    // group, most-specific prefix first. Stable so equal keys keep order.
    by_provider.sort_by(|a, b| {
        let ka = matches!(a.1.kind, Kind::Cloud) as u8;
        let kb = matches!(b.1.kind, Kind::Cloud) as u8;
        ka.cmp(&kb).then(b.0.cmp(&a.0))
    });

    let layers: Vec<Layer> = by_provider.into_iter().map(|(_, l)| l).collect();
    let summary = build_summary(&layers);
    Some(Resolution { layers, summary })
}

fn layer_desc(l: &Layer) -> String {
    let mut extra: Vec<String> = Vec::new();
    extra.push(l.kind.as_str().to_string());
    if !l.segments.is_empty() {
        extra.push(l.segments.join("/"));
    }
    if let Some(r) = &l.region {
        extra.push(r.clone());
    }
    if let Some(s) = &l.service {
        extra.push(s.clone());
    }
    format!("{} ({})", l.provider, extra.join(" · "))
}

fn build_summary(layers: &[Layer]) -> String {
    layers
        .iter()
        .map(layer_desc)
        .collect::<Vec<_>>()
        .join(" on ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Metadata, StoredEntry};

    fn entry(prefix: &str, provider: &str, meta: &[(&str, &str)]) -> StoredEntry {
        StoredEntry {
            prefix: prefix.to_string(),
            provider: provider.to_string(),
            region: None,
            service: None,
            metadata: Metadata {
                fields: meta
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            },
        }
    }

    #[test]
    fn neocloud_asn_files_classify_as_cloud() {
        for name in [
            "asn-coreweave-as33425",
            "asn-crusoe-as26356",
            "asn-nebius-as213291",
            "asn-voltagepark-as46082",
            "asn-tensorwave-as401319",
            "asn-fluidstack-as23112",
            "asn-nscale-as214659",
            "asn-together-as401506",
            "asn-core42-as218669",
            "asn-humain-as197858",
        ] {
            assert_eq!(classify(&canonical_provider(name)), Kind::Cloud, "{name}");
        }
    }

    #[test]
    fn ai_crawlers_and_labs_classify_as_service() {
        for name in [
            "googlebot",
            "googlebot-user-triggered-fetchers-google",
            "anthropic-bots",
            "asn-anthropic-as399358",
            "openai-chatgpt-agents",
            "mistral-mistralai-user",
            "asn-mistral-as209952",
            "apple-applebot",
            "asn-meta-as32934",
            "asn-groq-as40214",
        ] {
            assert_eq!(classify(&canonical_provider(name)), Kind::Service, "{name}");
        }
    }

    #[test]
    fn segments_are_lifted_out_of_metadata_into_summary() {
        let res = resolve(vec![
            (
                22,
                entry(
                    "216.73.216.0/22",
                    "anthropic-bots",
                    &[("segments", "frontier-lab")],
                ),
            ),
            (14, entry("34.160.0.0/14", "gcp", &[])),
        ])
        .unwrap();
        assert_eq!(res.layers[0].segments, vec!["frontier-lab"]);
        assert!(!res.layers[0].metadata.contains_key("segments"));
        assert!(res.layers[1].segments.is_empty());
        assert_eq!(
            res.summary,
            "anthropic-bots (service · frontier-lab) on gcp (cloud)"
        );
    }

    #[test]
    fn multiple_segments_join_with_slash() {
        let res = resolve(vec![(
            24,
            entry(
                "216.66.16.0/24",
                "asn-together-as401506",
                &[("segments", "neocloud,intermediary")],
            ),
        )])
        .unwrap();
        assert_eq!(res.summary, "together (cloud · neocloud/intermediary)");
    }
}
