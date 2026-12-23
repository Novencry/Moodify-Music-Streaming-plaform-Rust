//! GitHub-releases update check. Port of `src/services/UpdateChecker.*`
//! (version comparison + asset preference order).

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseUpdate {
    pub tag: String,
    pub download_url: String,
    pub installer_bytes: i64,
}

fn version_parts(version: &str) -> Vec<i64> {
    let mut text = version.trim().to_string();
    if text.starts_with('v') || text.starts_with('V') {
        text.remove(0);
    }
    let end = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    text.truncate(end);
    let mut numbers: Vec<i64> = text
        .split('.')
        .map(|piece| piece.parse::<i64>().unwrap_or(0))
        .collect();
    while numbers.len() < 3 {
        numbers.push(0);
    }
    numbers
}

pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    let a = version_parts(candidate);
    let b = version_parts(current);
    let n = a.len().max(b.len());
    for i in 0..n {
        let av = a.get(i).copied().unwrap_or(0);
        let bv = b.get(i).copied().unwrap_or(0);
        if av != bv {
            return av > bv;
        }
    }
    false
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Parses a GitHub latest-release payload, preferring
/// `MoodifyUpdater.exe` then `Moodify-Setup.exe` (the C++ order).
pub fn parse_release(json: &[u8]) -> Option<ReleaseUpdate> {
    let value: Value = serde_json::from_slice(json).ok()?;
    let root = value.as_object()?;
    let tag = root.get("tag_name").and_then(|v| v.as_str())?.to_string();
    let assets = root.get("assets").and_then(|v| v.as_array())?;
    for preferred in ["MoodifyUpdater.exe", "Moodify-Setup.exe"] {
        for asset in assets {
            let Some(obj) = asset.as_object() else {
                continue;
            };
            if obj.get("name").and_then(|v| v.as_str()) == Some(preferred) {
                return Some(ReleaseUpdate {
                    tag: tag.clone(),
                    download_url: obj
                        .get("browser_download_url")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    installer_bytes: obj.get("size").and_then(|v| v.as_i64()).unwrap_or(-1),
                });
            }
        }
    }
    None
}

pub async fn check_for_updates(
    client: &reqwest::Client,
    repository: &str,
) -> Result<Option<ReleaseUpdate>, String> {
    let url = format!("https://api.github.com/repos/{repository}/releases/latest");
    let bytes = client
        .get(&url)
        .header("User-Agent", format!("Moodify/{}", current_version()))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    let Some(release) = parse_release(&bytes) else {
        return Ok(None);
    };
    if is_newer_version(&release.tag, current_version()) {
        Ok(Some(release))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison_matches_cpp() {
        assert!(is_newer_version("v3.8.0", "3.7.1"));
        assert!(is_newer_version("3.7.2", "3.7.1"));
        assert!(is_newer_version("V4", "3.7.1"));
        assert!(!is_newer_version("3.7.1", "3.7.1"));
        assert!(!is_newer_version("v3.7.1-beta", "3.7.1"));
        assert!(!is_newer_version("3.6.9", "3.7.1"));
        assert!(is_newer_version("3.7.1.1", "3.7.1"));
    }

    #[test]
    fn asset_preference_order() {
        let json = br#"{"tag_name":"v3.8.0","assets":[{"name":"Moodify-Setup.exe","browser_download_url":"https://example.invalid/setup.exe","size":111},{"name":"MoodifyUpdater.exe","browser_download_url":"https://example.invalid/updater.exe","size":222}]}"#;
        let release = parse_release(json).expect("release");
        assert!(release.download_url.ends_with("updater.exe"));
        assert_eq!(release.installer_bytes, 222);
    }
}
