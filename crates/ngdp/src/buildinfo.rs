use std::path::Path;

use crate::{Error, bpsv::Bpsv, empty_to_none};

// Standard `.build.info` header; IM Size, Armadillo and Last Activated are not
// modelled but kept as empty cells so render() stays a valid table.
const HEADER: &str = "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildInfoRow {
    pub branch: String,
    pub active: bool,
    pub build_key: String,
    pub cdn_key: String,
    pub install_key: Option<String>,
    pub cdn_path: String,
    pub cdn_hosts: Vec<String>,
    pub cdn_servers: Vec<String>,
    pub tags: String,
    pub version: String,
    pub key_ring: Option<String>,
    pub product: String,
}

impl BuildInfoRow {
    /// De-duplicated whitespace tokens across `:` groups, with a trailing `?` stripped.
    pub fn tag_set(&self) -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        for group in self.tags.split(':') {
            for token in group.split_whitespace() {
                let token = token.strip_suffix('?').unwrap_or(token);
                if !token.is_empty() && !seen.iter().any(|t| t == token) {
                    seen.push(token.to_string());
                }
            }
        }
        seen
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildInfo {
    pub rows: Vec<BuildInfoRow>,
}

impl BuildInfo {
    pub fn parse(text: &str) -> Result<Self, Error> {
        let b = Bpsv::parse(text)?;
        let col = |name: &str| b.column(name).ok_or_else(|| Error::MissingColumn(name.to_string()));
        let branch = col("Branch")?;
        let active = col("Active")?;
        let build_key = col("Build Key")?;
        let cdn_key = col("CDN Key")?;
        let install_key = col("Install Key")?;
        let cdn_path = col("CDN Path")?;
        let cdn_hosts = col("CDN Hosts")?;
        let cdn_servers = col("CDN Servers")?;
        let tags = col("Tags")?;
        let version = col("Version")?;
        let key_ring = col("KeyRing")?;
        let product = col("Product")?;

        let mut rows = Vec::with_capacity(b.rows.len());
        for row in &b.rows {
            rows.push(BuildInfoRow {
                branch: row[branch].clone(),
                active: row[active] == "1",
                build_key: row[build_key].clone(),
                cdn_key: row[cdn_key].clone(),
                install_key: empty_to_none(&row[install_key]),
                cdn_path: row[cdn_path].clone(),
                cdn_hosts: row[cdn_hosts].split_whitespace().map(str::to_string).collect(),
                cdn_servers: row[cdn_servers].split_whitespace().map(str::to_string).collect(),
                tags: row[tags].clone(),
                version: row[version].clone(),
                key_ring: empty_to_none(&row[key_ring]),
                product: row[product].clone(),
            });
        }
        Ok(BuildInfo { rows })
    }

    pub fn read(path: &Path) -> Result<Self, Error> {
        let text = std::fs::read_to_string(path)?;
        Self::parse(&text)
    }

    pub fn product(&self, product: &str) -> Option<&BuildInfoRow> {
        self.rows.iter().find(|r| r.product == product)
    }

    pub fn render(&self) -> String {
        let mut out = String::from(HEADER);
        out.push('\n');
        for row in &self.rows {
            let cells = [
                row.branch.clone(),
                if row.active { "1".to_string() } else { "0".to_string() },
                row.build_key.clone(),
                row.cdn_key.clone(),
                row.install_key.clone().unwrap_or_default(),
                String::new(),
                row.cdn_path.clone(),
                row.cdn_hosts.join(" "),
                row.cdn_servers.join(" "),
                row.tags.clone(),
                String::new(),
                String::new(),
                row.version.clone(),
                row.key_ring.clone().unwrap_or_default(),
                row.product.clone(),
            ];
            out.push_str(&cells.join("|"));
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0
wow_live|1|aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa|bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb|cccccccccccccccccccccccccccccccc|12345|tpr/wow|level3.blizzard.com|http://level3.blizzard.com|Windows x86_64 EU? acct-DEU? geoip-DE? enUS speech?:Windows x86_64 EU? acct-DEU? geoip-DE? enUS text?|0||11.0.2.12345|dddddddddddddddddddddddddddddddd|wow
wow_live_ptr|0|eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee|ffffffffffffffffffffffffffffffff||67890|tpr/wow|level3.blizzard.com|http://level3.blizzard.com|Windows x86_64 enUS text?|0||11.0.2.67890||wowxptr
";

    #[test]
    fn round_trips_through_render() {
        let info = BuildInfo::parse(SAMPLE).unwrap();
        assert_eq!(info.rows.len(), 2);

        let rendered = info.render();
        let reparsed = BuildInfo::parse(&rendered).unwrap();
        assert_eq!(reparsed.rows.len(), 2);

        // IM Size / Armadillo / Last Activated are intentionally not retained.
        assert_eq!(reparsed.rows[0], info.rows[0]);
        assert_eq!(reparsed.rows[1], info.rows[1]);
    }

    #[test]
    fn parses_optional_fields() {
        let info = BuildInfo::parse(SAMPLE).unwrap();
        let retail = &info.rows[0];
        assert_eq!(retail.branch, "wow_live");
        assert!(retail.active);
        assert_eq!(retail.install_key.as_deref(), Some("cccccccccccccccccccccccccccccccc"));
        assert_eq!(retail.key_ring.as_deref(), Some("dddddddddddddddddddddddddddddddd"));
        assert_eq!(retail.product, "wow");
        assert_eq!(retail.cdn_hosts, vec!["level3.blizzard.com"]);

        let ptr = &info.rows[1];
        assert!(!ptr.active);
        assert_eq!(ptr.install_key, None);
        assert_eq!(ptr.key_ring, None);
        assert_eq!(ptr.product, "wowxptr");
    }

    #[test]
    fn product_lookup_works() {
        let info = BuildInfo::parse(SAMPLE).unwrap();
        assert_eq!(info.product("wow").unwrap().branch, "wow_live");
        assert_eq!(info.product("wowxptr").unwrap().branch, "wow_live_ptr");
        assert!(info.product("wowt").is_none());
    }

    #[test]
    fn tag_set_strips_question_marks_and_dedups() {
        let info = BuildInfo::parse(SAMPLE).unwrap();
        assert_eq!(
            info.rows[0].tag_set(),
            vec![
                "Windows",
                "x86_64",
                "EU",
                "acct-DEU",
                "geoip-DE",
                "enUS",
                "speech",
                "text"
            ]
        );
    }
}
