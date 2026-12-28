use crate::{Error, bpsv::Bpsv, empty_to_none};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionEntry {
    pub region: String,
    pub build_config: String,
    pub cdn_config: String,
    pub key_ring: Option<String>,
    pub build_id: u32,
    pub versions_name: String,
    pub product_config: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdnEntry {
    pub name: String,
    pub path: String,
    pub hosts: Vec<String>,
    pub servers: Vec<String>,
    pub config_path: String,
}

/// Client for the version service the official downloader asks (`<region>.version.battle.net`).
#[derive(Debug, Clone)]
pub struct PatchClient {
    client: reqwest::Client,
    base: Option<String>,
}

impl PatchClient {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            client: crate::build_client(),
            base: None,
        }
    }

    /// Override the region host so tests can point at a local server.
    pub fn with_base(base: impl Into<String>) -> Self {
        Self {
            client: crate::build_client(),
            base: Some(base.into()),
        }
    }

    pub async fn versions(&self, region: &str, product: &str) -> Result<Vec<VersionEntry>, Error> {
        let text = self.get(region, product, "versions").await?;
        let entries = parse_versions(&text)?;
        // The service returns every region; keep only the requested one when present.
        let filtered: Vec<VersionEntry> = entries
            .iter()
            .filter(|e| e.region == region)
            .cloned()
            .collect();
        if filtered.is_empty() {
            Ok(entries)
        } else {
            Ok(filtered)
        }
    }

    pub async fn cdns(&self, region: &str, product: &str) -> Result<Vec<CdnEntry>, Error> {
        let text = self.get(region, product, "cdns").await?;
        parse_cdns(&text)
    }

    async fn get(&self, region: &str, product: &str, endpoint: &str) -> Result<String, Error> {
        let url = match &self.base {
            Some(base) => format!("{}/{}/{}", base.trim_end_matches('/'), product, endpoint),
            None => service_url(region, product, endpoint),
        };
        let resp = self.client.get(&url).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(Error::HttpStatus {
                status: status.as_u16(),
                url,
            });
        }
        Ok(text)
    }
}

fn service_url(region: &str, product: &str, endpoint: &str) -> String {
    let domain = if region == "cn" { "battlenet.com.cn" } else { "battle.net" };
    format!("https://{region}.version.{domain}/v2/products/{product}/{endpoint}")
}

pub fn parse_versions(text: &str) -> Result<Vec<VersionEntry>, Error> {
    let b = Bpsv::parse(text)?;
    let col = |name: &str| b.column(name).ok_or_else(|| Error::MissingColumn(name.to_string()));
    let region = col("Region")?;
    let build_config = col("BuildConfig")?;
    let cdn_config = col("CDNConfig")?;
    let key_ring = col("KeyRing")?;
    let build_id = col("BuildId")?;
    let versions_name = col("VersionsName")?;
    let product_config = col("ProductConfig")?;

    let mut out = Vec::with_capacity(b.rows.len());
    for row in &b.rows {
        let id: u32 = row[build_id]
            .parse()
            .map_err(|_| Error::InvalidBuildId(row[build_id].clone()))?;
        out.push(VersionEntry {
            region: row[region].clone(),
            build_config: row[build_config].clone(),
            cdn_config: row[cdn_config].clone(),
            key_ring: empty_to_none(&row[key_ring]),
            build_id: id,
            versions_name: row[versions_name].clone(),
            product_config: empty_to_none(&row[product_config]),
        });
    }
    Ok(out)
}

pub fn parse_cdns(text: &str) -> Result<Vec<CdnEntry>, Error> {
    let b = Bpsv::parse(text)?;
    let col = |name: &str| b.column(name).ok_or_else(|| Error::MissingColumn(name.to_string()));
    let name = col("Name")?;
    let path = col("Path")?;
    let hosts = col("Hosts")?;
    let servers = col("Servers")?;
    let config_path = col("ConfigPath")?;

    let mut out = Vec::with_capacity(b.rows.len());
    for row in &b.rows {
        out.push(CdnEntry {
            name: row[name].clone(),
            path: row[path].clone(),
            hosts: row[hosts].split_whitespace().map(str::to_string).collect(),
            servers: row[servers].split_whitespace().map(str::to_string).collect(),
            config_path: row[config_path].clone(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(crate::fixture_path(name)).unwrap()
    }

    #[test]
    fn parses_versions_fixture() {
        let entries = parse_versions(&fixture("versions.bpsv")).unwrap();
        assert_eq!(entries.len(), 5);

        let us = &entries[0];
        assert_eq!(us.region, "us");
        assert_eq!(us.build_id, 9922);
        assert_eq!(us.versions_name, "2.42.2.9922");
        assert_eq!(us.build_config, "808c9bfbd04069f2e6d933cd01d21dfd");
        assert_eq!(us.cdn_config, "9710d23d3e98a0472b78f7639f2da290");
        assert_eq!(us.key_ring, None);
        assert_eq!(
            us.product_config.as_deref(),
            Some("bf4bddf3db7a5e2eb9f36b9304b47816")
        );
    }

    #[test]
    fn parses_cdns_fixture() {
        let entries = parse_cdns(&fixture("cdns.bpsv")).unwrap();
        assert_eq!(entries.len(), 5);

        let us = &entries[0];
        assert_eq!(us.name, "us");
        assert_eq!(us.path, "tpr/bnt001");
        assert_eq!(us.config_path, "tpr/configs/data");
        assert_eq!(us.hosts, vec!["level3.blizzard.com", "us.cdn.blizzard.com"]);
        assert_eq!(us.servers[0], "http://level3.blizzard.com/?maxhosts=4");
    }

    #[test]
    fn the_service_has_a_host_per_region() {
        assert_eq!(service_url("eu", "wow", "versions"), "https://eu.version.battle.net/v2/products/wow/versions");
        assert_eq!(service_url("cn", "wow", "cdns"), "https://cn.version.battlenet.com.cn/v2/products/wow/cdns");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn versions_with_base_filters_region() {
        let body = fixture("versions.bpsv");
        let addr = crate::test_http::spawn(move |req| {
            assert_eq!(req.header("user-agent"), Some("agent/2.42.2.9922"));
            (200, vec![], body.clone().into_bytes())
        })
        .await;

        let client = PatchClient::with_base(format!("http://{addr}"));
        let entries = client.versions("eu", "agent").await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].region, "eu");
        assert_eq!(entries[0].build_id, 9922);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cdns_with_base_reads_all_regions() {
        let body = fixture("cdns.bpsv");
        let addr = crate::test_http::spawn(move |_req| (200, vec![], body.clone().into_bytes())).await;

        let client = PatchClient::with_base(format!("http://{addr}"));
        let entries = client.cdns("us", "agent").await.unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].path, "tpr/bnt001");
    }

    #[tokio::test]
    #[ignore = "live network"]
    async fn live_versions() {
        let client = PatchClient::new();
        let entries = client.versions("us", "agent").await.unwrap();
        assert!(!entries.is_empty());
    }

    #[tokio::test]
    #[ignore = "live network"]
    async fn live_cdns() {
        let client = PatchClient::new();
        let entries = client.cdns("us", "agent").await.unwrap();
        assert!(!entries.is_empty());
    }
}
