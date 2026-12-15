use anyhow::{Result, bail};
use std::cmp::Ordering;
use std::fmt;

/// SemVer 2.0 version parser and comparator.
///
/// Supports optional leading `v`/`V` (e.g. `v1.5.6`), standard dot-separated
/// pre-release identifiers (`1.6.0-alpha.2 < 1.6.0-alpha.10`), and strict
/// SemVer 2.0 precedence (numeric identifiers compared numerically; alphanumeric
/// identifiers compared in ASCII sort order; numeric < non-numeric).
/// Build metadata (`+commitHash`) is preserved for inspection and ignored during precedence comparison.
#[derive(Debug, Clone)]
pub struct SemanticVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: String,
    prerelease_identifiers: Vec<String>,
    pub build_metadata: String,
}

impl SemanticVersion {
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        let trimmed = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        if trimmed.is_empty() {
            bail!("无效的 SemVer 2.0 版本号：{input}");
        }

        let (without_build, build_metadata) = match trimmed.split_once('+') {
            Some((left, build)) => {
                if !is_valid_build_metadata(build) {
                    bail!("无效的 SemVer 2.0 构建元数据：{input}");
                }
                (left, build.to_string())
            }
            None => (trimmed, String::new()),
        };

        let (core, prerelease, prerelease_identifiers) = match without_build.split_once('-') {
            Some((left, pre)) => {
                if pre.is_empty() {
                    bail!("无效的 SemVer 2.0 预发布标识：{input}");
                }
                let mut ids = Vec::new();
                for segment in pre.split('.') {
                    if !is_valid_prerelease_identifier(segment) {
                        bail!("无效的 SemVer 2.0 预发布标识：{input}");
                    }
                    ids.push(segment.to_string());
                }
                (left, pre.to_string(), ids)
            }
            None => (without_build, String::new(), Vec::new()),
        };

        let mut parts = core.split('.');
        let (Some(major_str), Some(minor_str), Some(patch_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            bail!("无效的 SemVer 2.0 版本号：{input}");
        };

        let major = parse_core_number(major_str, input)?;
        let minor = parse_core_number(minor_str, input)?;
        let patch = parse_core_number(patch_str, input)?;

        Ok(Self {
            major,
            minor,
            patch,
            prerelease,
            prerelease_identifiers,
            build_metadata,
        })
    }

    pub fn try_parse(input: &str) -> Option<Self> {
        Self::parse(input).ok()
    }

    pub fn is_prerelease(&self) -> bool {
        !self.prerelease_identifiers.is_empty()
    }

    /// Normalized version string without leading `v` or `+buildMetadata` (e.g. `1.6.0-preview1`).
    pub fn normalized_string(&self) -> String {
        if self.is_prerelease() {
            format!(
                "{}.{}.{}-{}",
                self.major, self.minor, self.patch, self.prerelease
            )
        } else {
            format!("{}.{}.{}", self.major, self.minor, self.patch)
        }
    }
}

impl fmt::Display for SemanticVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.build_metadata.is_empty() {
            write!(f, "{}", self.normalized_string())
        } else {
            write!(f, "{}+{}", self.normalized_string(), self.build_metadata)
        }
    }
}

impl PartialEq for SemanticVersion {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for SemanticVersion {}

impl PartialOrd for SemanticVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemanticVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (self.is_prerelease(), other.is_prerelease()) {
                (false, false) => Ordering::Equal,
                (false, true) => Ordering::Greater,
                (true, false) => Ordering::Less,
                (true, true) => {
                    for (left, right) in self
                        .prerelease_identifiers
                        .iter()
                        .zip(other.prerelease_identifiers.iter())
                    {
                        let cmp = compare_prerelease_identifier(left, right);
                        if cmp != Ordering::Equal {
                            return cmp;
                        }
                    }
                    self.prerelease_identifiers
                        .len()
                        .cmp(&other.prerelease_identifiers.len())
                }
            })
    }
}

fn parse_core_number(segment: &str, raw_input: &str) -> Result<u64> {
    if segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
        bail!("无效的 SemVer 2.0 版本号：{raw_input}");
    }
    if segment.len() > 1 && segment.starts_with('0') {
        bail!("无效的 SemVer 2.0 版本号（不允许前导零）：{raw_input}");
    }
    segment
        .parse::<u64>()
        .map_err(|_| anyhow::anyhow!("无效的 SemVer 2.0 版本号：{raw_input}"))
}

fn is_valid_prerelease_identifier(segment: &str) -> bool {
    if segment.is_empty() {
        return false;
    }
    if !segment
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return false;
    }
    if is_ascii_digits_only(segment) && segment.len() > 1 && segment.starts_with('0') {
        return false;
    }
    true
}

fn is_valid_build_metadata(build: &str) -> bool {
    if build.is_empty() {
        return false;
    }
    build.split('.').all(|segment| {
        !segment.is_empty()
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn is_ascii_digits_only(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn compare_numeric_strings(left: &str, right: &str) -> Ordering {
    let left_trimmed = left.trim_start_matches('0');
    let right_trimmed = right.trim_start_matches('0');
    left_trimmed
        .len()
        .cmp(&right_trimmed.len())
        .then_with(|| left_trimmed.cmp(right_trimmed))
}

fn compare_prerelease_identifier(left: &str, right: &str) -> Ordering {
    let left_numeric = is_ascii_digits_only(left);
    let right_numeric = is_ascii_digits_only(right);

    // SemVer 2.0 rule 11.4.1: identifiers consisting of only digits are compared numerically.
    if left_numeric && right_numeric {
        return compare_numeric_strings(left, right);
    }
    // SemVer 2.0 rule 11.4.3: numeric identifiers always have lower precedence than non-numeric.
    if left_numeric {
        return Ordering::Less;
    }
    if right_numeric {
        return Ordering::Greater;
    }

    // SemVer 2.0 rule 11.4.2: identifiers with letters or hyphens are compared lexically in ASCII sort order.
    left.cmp(right)
}

#[cfg(test)]
mod tests {
    use super::SemanticVersion;

    #[test]
    fn parses_standard_and_v_prefixed_versions() {
        let a = SemanticVersion::parse("1.5.5").unwrap();
        let b = SemanticVersion::parse("v1.5.6").unwrap();
        let c = SemanticVersion::parse("V1.6.0-preview1+abc123").unwrap();
        assert_eq!(a.normalized_string(), "1.5.5");
        assert_eq!(b.normalized_string(), "1.5.6");
        assert_eq!(c.normalized_string(), "1.6.0-preview1");
        assert_eq!(c.build_metadata, "abc123");
        assert!(a < b);
        assert!(b < c);
    }

    #[test]
    fn compares_prerelease_versions_strictly_per_semver2() {
        // SemVer 2.0 spec precedence:
        // 1.0.0-alpha < 1.0.0-alpha.1 < 1.0.0-alpha.beta < 1.0.0-beta < 1.0.0-beta.2 < 1.0.0-beta.11 < 1.0.0-rc.1 < 1.0.0
        let versions = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.2",
            "1.0.0-alpha.10",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-preview",
            "1.0.0-preview1",
            "1.0.0-preview10",
            "1.0.0-preview2",
            "1.0.0-rc.1",
            "1.0.0",
        ]
        .into_iter()
        .map(|s| SemanticVersion::parse(s).unwrap())
        .collect::<Vec<_>>();

        for window in versions.windows(2) {
            assert!(
                window[0] < window[1],
                "expected {} < {}",
                window[0],
                window[1]
            );
        }
    }

    #[test]
    fn ignores_build_metadata_in_equality_and_rejects_invalid_inputs() {
        let left = SemanticVersion::parse("1.5.6+build.1").unwrap();
        let right = SemanticVersion::parse("v1.5.6+build.2").unwrap();
        assert_eq!(left, right);

        for invalid in [
            "", "1.5", "01.5.5", "1.5.5-", "1.5.5+", "1.5.5-01", "vv1.5.5", "1.5.5.0",
        ] {
            assert!(
                SemanticVersion::parse(invalid).is_err(),
                "expected invalid version to fail: {invalid}"
            );
        }
    }
}
