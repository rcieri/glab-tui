//! The CI caches behind the Cache tab, and what the tab decides from them.
//!
//! GitHub Actions caches are listed one by one (`gh cache list`) and deleted
//! by id (`gh cache delete`). GitLab has no per-cache API: its only cache
//! action is clearing the project's runner caches, which has no listing at
//! all, so the tab offers that one action there. `Capabilities::LIST_CACHES`
//! and `Capabilities::CLEAR_RUNNER_CACHES` say which host does which.
//!
//! The functions here are pure: the quota bar's level and percentage, the
//! unused-for-a-week preselection, what a delete targets and how the
//! confirmation words it. The backends only fetch and delete.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use std::collections::HashSet;

use crate::domain::client::GitlabClient;
use crate::scope::Scope;
use crate::utils::format::{format_ref, parse_rfc3339};

const BYTES_PER_GIB: u64 = 1 << 30;
const BYTES_PER_MIB: u64 = 1 << 20;
const BYTES_PER_KIB: u64 = 1 << 10;

/// GitHub's default cache limit for a repository, used when the limit cannot
/// be read (reading it needs the `admin:repository` scope).
pub const DEFAULT_QUOTA_BYTES: u64 = 10 * BYTES_PER_GIB;

/// The quota bar turns warning above this share of the limit.
pub const QUOTA_WARNING_PERCENT: u64 = 80;
/// The quota bar turns danger above this share of the limit.
pub const QUOTA_DANGER_PERCENT: u64 = 95;

/// `D` preselects the caches idle for more than this many days.
pub const UNUSED_DAYS: i64 = 7;
/// GitHub evicts a cache a week after its last use, so a cache idle for this
/// many days is one the next two days would evict anyway.
pub const NEAR_EVICTION_DAYS: i64 = UNUSED_DAYS - 2;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiCache {
    pub id: u64,
    pub key: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub size_in_bytes: u64,
    pub created_at: String,
    pub last_accessed_at: String,
}

impl CiCache {
    /// How long ago the cache was last restored or saved; `None` when the
    /// host sent no readable time.
    pub fn idle_for(&self, now: DateTime<Utc>) -> Option<Duration> {
        parse_rfc3339(&self.last_accessed_at).map(|last| now - last)
    }

    /// The Used column: `42m`, `3h` or `6d`.
    pub fn idle_label(&self, now: DateTime<Utc>) -> String {
        self.idle_for(now)
            .map_or_else(|| "-".to_string(), format_idle)
    }

    pub fn is_near_eviction(&self, now: DateTime<Utc>) -> bool {
        self.idle_for(now)
            .is_some_and(|idle| idle >= Duration::days(NEAR_EVICTION_DAYS))
    }
}

/// `42m`, `3h`, `6d`: the largest whole unit, never negative.
pub fn format_idle(idle: Duration) -> String {
    let idle = idle.max(Duration::zero());
    if idle < Duration::hours(1) {
        format!("{}m", idle.num_minutes())
    } else if idle < Duration::days(1) {
        format!("{}h", idle.num_hours())
    } else {
        format!("{}d", idle.num_days())
    }
}

/// `1.9 GB`, `612 MB`, `0 B`: binary units under GitHub's own labels, with
/// one decimal below ten unless that decimal is zero.
pub fn format_bytes(bytes: u64) -> String {
    let scaled = |unit: u64, label: &str| {
        let value = bytes as f64 / unit as f64;
        let rounded = if value < 10.0 {
            (value * 10.0).round() / 10.0
        } else {
            value.round()
        };
        if rounded.fract() == 0.0 {
            format!("{rounded:.0} {label}")
        } else {
            format!("{rounded:.1} {label}")
        }
    };
    if bytes >= BYTES_PER_GIB {
        scaled(BYTES_PER_GIB, "GB")
    } else if bytes >= BYTES_PER_MIB {
        scaled(BYTES_PER_MIB, "MB")
    } else if bytes >= BYTES_PER_KIB {
        scaled(BYTES_PER_KIB, "KB")
    } else {
        format!("{bytes} B")
    }
}

pub fn total_size_bytes<'a>(caches: impl IntoIterator<Item = &'a CiCache>) -> u64 {
    caches.into_iter().map(|cache| cache.size_in_bytes).sum()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheQuota {
    pub used_bytes: u64,
    pub limit_bytes: u64,
    pub count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaLevel {
    Normal,
    Warning,
    Danger,
}

impl CacheQuota {
    /// The share of the limit in use, rounded to the nearest percent and
    /// capped at 100 for the bar.
    pub fn percent(&self) -> u64 {
        if self.limit_bytes == 0 {
            return 0;
        }
        let used = u128::from(self.used_bytes) * 100;
        let limit = u128::from(self.limit_bytes);
        u64::try_from((used + limit / 2) / limit)
            .unwrap_or(u64::MAX)
            .min(100)
    }

    /// Warning above [`QUOTA_WARNING_PERCENT`] and danger above
    /// [`QUOTA_DANGER_PERCENT`], compared exactly rather than on the rounded
    /// percentage, so 95.4% reads danger while the bar says 95%.
    pub fn level(&self) -> QuotaLevel {
        let used = u128::from(self.used_bytes) * 100;
        let limit = u128::from(self.limit_bytes);
        if used > limit * u128::from(QUOTA_DANGER_PERCENT) {
            QuotaLevel::Danger
        } else if used > limit * u128::from(QUOTA_WARNING_PERCENT) {
            QuotaLevel::Warning
        } else {
            QuotaLevel::Normal
        }
    }
}

/// What one Cache tab refresh brings: the caches and, when the host
/// reported it, the repository's usage against its limit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheListing {
    pub caches: Vec<CiCache>,
    pub quota: Option<CacheQuota>,
}

/// The ids of the caches idle for more than `threshold`. A cache with no
/// readable last-use time is never preselected.
pub fn unused_cache_ids<'a>(
    caches: impl IntoIterator<Item = &'a CiCache>,
    now: DateTime<Utc>,
    threshold: Duration,
) -> Vec<u64> {
    caches
        .into_iter()
        .filter(|cache| cache.idle_for(now).is_some_and(|idle| idle > threshold))
        .map(|cache| cache.id)
        .collect()
}

/// What `d` deletes: the selected caches when any is selected, else the
/// highlighted one. Largest first, so the confirmation leads with what frees
/// the most.
pub fn deletion_targets<'a>(
    caches: &'a [CiCache],
    selected: &HashSet<u64>,
    highlighted: Option<&'a CiCache>,
) -> Vec<&'a CiCache> {
    let mut targets: Vec<&CiCache> = if selected.is_empty() {
        highlighted.into_iter().collect()
    } else {
        caches
            .iter()
            .filter(|cache| selected.contains(&cache.id))
            .collect()
    };
    targets.sort_by(|a, b| {
        b.size_in_bytes
            .cmp(&a.size_in_bytes)
            .then_with(|| a.key.cmp(&b.key))
    });
    targets
}

/// The confirmation's closing line: what the delete frees and who pays for
/// it. A cache is only restored by a run on its own ref, so the next run on
/// each of those refs starts from scratch.
pub fn deletion_summary(targets: &[CiCache]) -> String {
    let freed = format_bytes(total_size_bytes(targets));
    let mut refs: Vec<&str> = targets
        .iter()
        .map(|cache| cache.ref_name.as_str())
        .collect();
    refs.sort_unstable();
    refs.dedup();
    let rebuilds = match refs.as_slice() {
        [] => return format!("Frees {freed}."),
        [only] => format!("Next run on {} rebuilds from scratch.", format_ref(only)),
        many => format!("Next runs on {} refs rebuild from scratch.", many.len()),
    };
    format!("Frees {freed}. {rebuilds}")
}

pub async fn list_caches(client: &GitlabClient, scope: &Scope) -> Result<CacheListing> {
    let Scope::Repository(project) = scope else {
        anyhow::bail!("CI caches are listed per repository, not for {scope}");
    };
    let (caches, quota) = tokio::join!(
        client.backend.list_ci_caches(project, client.page_size),
        client.backend.ci_cache_quota(project),
    );
    Ok(CacheListing {
        caches: caches?,
        quota: quota.ok(),
    })
}

pub async fn delete_cache(client: &GitlabClient, project: &str, cache_id: u64) -> Result<()> {
    client.backend.delete_ci_cache(project, cache_id).await
}

pub async fn clear_runner_caches(client: &GitlabClient, project: &str) -> Result<()> {
    client.backend.clear_runner_caches(project).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        parse_rfc3339("2026-12-05T12:00:00Z").expect("a literal timestamp")
    }

    fn caches(json: &str) -> Vec<CiCache> {
        serde_json::from_str(json).expect("a literal cache list")
    }

    fn quota(used_gib_tenths: u64) -> CacheQuota {
        CacheQuota {
            used_bytes: used_gib_tenths * BYTES_PER_GIB / 10,
            limit_bytes: DEFAULT_QUOTA_BYTES,
            count: 1,
        }
    }

    const FIVE: &str = r#"[
        {"id":1,"key":"cargo-linux","ref":"refs/heads/main","sizeInBytes":2040109465,
         "createdAt":"2026-12-04T10:00:00Z","lastAccessedAt":"2026-12-05T10:00:00Z"},
        {"id":2,"key":"cargo-pr","ref":"refs/pull/42/merge","sizeInBytes":1932735283,
         "createdAt":"2026-11-20T10:00:00Z","lastAccessedAt":"2026-11-29T12:00:00Z"},
        {"id":3,"key":"node-modules","ref":"refs/heads/main","sizeInBytes":641728512,
         "createdAt":"2026-11-01T10:00:00Z","lastAccessedAt":"2026-11-28T11:59:59Z"},
        {"id":4,"key":"exactly-a-week","ref":"refs/heads/main","sizeInBytes":1,
         "createdAt":"2026-11-01T10:00:00Z","lastAccessedAt":"2026-11-28T12:00:00Z"},
        {"id":5,"key":"unreadable","ref":"refs/heads/main","sizeInBytes":1,
         "createdAt":"2026-11-01T10:00:00Z","lastAccessedAt":"never"}
    ]"#;

    #[test]
    fn quota_is_normal_up_to_eighty_percent_and_warns_above() {
        assert_eq!(quota(80).level(), QuotaLevel::Normal);
        assert_eq!(quota(81).level(), QuotaLevel::Warning);
    }

    #[test]
    fn quota_warns_up_to_ninety_five_percent_and_is_danger_above() {
        assert_eq!(quota(95).level(), QuotaLevel::Warning);
        let just_over = CacheQuota {
            used_bytes: DEFAULT_QUOTA_BYTES / 100 * 95 + 1_000_000,
            limit_bytes: DEFAULT_QUOTA_BYTES,
            count: 1,
        };
        assert_eq!(just_over.level(), QuotaLevel::Danger);
    }

    #[test]
    fn quota_percent_rounds_to_the_nearest_and_stops_at_a_full_bar() {
        assert_eq!(quota(84).percent(), 84);
        let over_full = CacheQuota {
            used_bytes: DEFAULT_QUOTA_BYTES * 2,
            limit_bytes: DEFAULT_QUOTA_BYTES,
            count: 9,
        };
        assert_eq!(over_full.percent(), 100);
        assert_eq!(over_full.level(), QuotaLevel::Danger);
    }

    #[test]
    fn quota_without_a_limit_reads_empty_instead_of_dividing_by_zero() {
        let unlimited = CacheQuota {
            used_bytes: 5,
            limit_bytes: 0,
            count: 1,
        };
        assert_eq!(unlimited.percent(), 0);
    }

    #[test]
    fn unused_preselection_takes_only_caches_idle_for_more_than_seven_days() {
        let listed = caches(FIVE);
        assert_eq!(
            unused_cache_ids(&listed, now(), Duration::days(UNUSED_DAYS)),
            [3]
        );
    }

    #[test]
    fn unused_preselection_skips_caches_with_an_unreadable_last_use() {
        let listed = caches(FIVE);
        assert!(!unused_cache_ids(&listed, now(), Duration::zero()).contains(&5));
    }

    #[test]
    fn deletion_targets_prefer_the_selection_over_the_highlighted_row_largest_first() {
        let listed = caches(FIVE);
        let selected: HashSet<u64> = HashSet::from([2, 3, 1]);
        let ids: Vec<u64> = deletion_targets(&listed, &selected, listed.get(3))
            .iter()
            .map(|cache| cache.id)
            .collect();
        assert_eq!(ids, [1, 2, 3]);
    }

    #[test]
    fn deletion_targets_fall_back_to_the_highlighted_row() {
        let listed = caches(FIVE);
        let ids: Vec<u64> = deletion_targets(&listed, &HashSet::new(), listed.get(1))
            .iter()
            .map(|cache| cache.id)
            .collect();
        assert_eq!(ids, [2]);
        assert!(deletion_targets(&listed, &HashSet::new(), None).is_empty());
    }

    #[test]
    fn deletion_summary_names_the_one_ref_that_rebuilds() {
        let listed = caches(FIVE);
        let main_only = [listed[0].clone(), listed[2].clone()];
        assert_eq!(
            deletion_summary(&main_only),
            "Frees 2.5 GB. Next run on main rebuilds from scratch."
        );
    }

    #[test]
    fn deletion_summary_counts_the_refs_when_several_rebuild() {
        let listed = caches(FIVE);
        assert_eq!(
            deletion_summary(&listed[..2]),
            "Frees 3.7 GB. Next runs on 2 refs rebuild from scratch."
        );
    }

    #[test]
    fn idle_label_uses_the_largest_whole_unit() {
        let listed = caches(FIVE);
        let labels: Vec<String> = listed.iter().map(|c| c.idle_label(now())).collect();
        assert_eq!(labels, ["2h", "6d", "7d", "7d", "-"]);
        assert_eq!(format_idle(Duration::minutes(42)), "42m");
        assert_eq!(format_idle(Duration::minutes(-5)), "0m");
    }

    #[test]
    fn a_cache_is_near_eviction_five_days_after_its_last_use() {
        let listed = caches(FIVE);
        let near: Vec<bool> = listed.iter().map(|c| c.is_near_eviction(now())).collect();
        assert_eq!(near, [false, true, true, true, false]);
    }

    #[test]
    fn bytes_read_in_the_largest_unit_with_one_decimal_below_ten() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(612 * BYTES_PER_MIB), "612 MB");
        assert_eq!(format_bytes(2 * BYTES_PER_GIB), "2 GB");
        assert_eq!(format_bytes(BYTES_PER_GIB * 19 / 10), "1.9 GB");
        assert_eq!(
            format_bytes(10 * BYTES_PER_GIB + BYTES_PER_GIB / 2),
            "11 GB"
        );
    }

    #[test]
    fn a_cache_parses_from_gh_json_with_its_ref_field() {
        let listed = caches(FIVE);
        assert_eq!(listed[1].ref_name, "refs/pull/42/merge");
        assert_eq!(listed[1].size_in_bytes, 1_932_735_283);
    }
}
