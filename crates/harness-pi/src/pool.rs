use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use harness_core::{GitSha, ProjectId, Role};
use serde::{Deserialize, Serialize};

/// Exact cache key required for warm session reuse. Any mismatch forces cold start / eviction.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WarmSessionKey {
    pub project_id: ProjectId,
    pub role: Role,
    pub policy_revision: u32,
    pub base_sha: GitSha,
    pub worktree_path: PathBuf,
}

#[derive(Debug)]
struct PoolEntry<T> {
    key: WarmSessionKey,
    value: T,
    inserted_at: Instant,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolMetrics {
    pub hits: u64,
    pub misses: u64,
    pub releases: u64,
    pub evictions: u64,
    pub current_idle: usize,
}

/// Bounded TTL warm-session pool isolated strictly by project, role, policy revision, base SHA, and worktree.
pub struct WarmSessionPool<T> {
    max_idle: usize,
    ttl: Duration,
    idle: VecDeque<PoolEntry<T>>,
    metrics: PoolMetrics,
}

impl<T> WarmSessionPool<T> {
    pub fn new(max_idle: usize, ttl: Duration) -> Self {
        Self {
            max_idle: max_idle.max(1),
            ttl,
            idle: VecDeque::new(),
            metrics: PoolMetrics::default(),
        }
    }

    /// Acquires an idle warm session ONLY when all 5 isolation tuple fields match identically.
    pub fn acquire(&mut self, key: &WarmSessionKey) -> Option<T> {
        self.evict_expired();
        if let Some(idx) = self.idle.iter().position(|e| &e.key == key) {
            let entry = self.idle.remove(idx)?;
            self.metrics.hits += 1;
            self.metrics.current_idle = self.idle.len();
            Some(entry.value)
        } else {
            self.metrics.misses += 1;
            None
        }
    }

    pub fn release(&mut self, key: WarmSessionKey, value: T) {
        self.evict_expired();
        while self.idle.len() >= self.max_idle {
            if self.idle.pop_front().is_some() {
                self.metrics.evictions += 1;
            }
        }
        self.idle.push_back(PoolEntry {
            key,
            value,
            inserted_at: Instant::now(),
        });
        self.metrics.releases += 1;
        self.metrics.current_idle = self.idle.len();
    }

    /// Evicts any idle warm session whose policy revision is older than `new_policy_revision`.
    pub fn evict_for_policy_change(
        &mut self,
        project_id: &ProjectId,
        new_policy_revision: u32,
    ) -> usize {
        let before = self.idle.len();
        self.idle.retain(|entry| {
            !(entry.key.project_id == *project_id
                && entry.key.policy_revision != new_policy_revision)
        });
        let removed = before.saturating_sub(self.idle.len());
        self.metrics.evictions += removed as u64;
        self.metrics.current_idle = self.idle.len();
        removed
    }

    pub fn evict_for_worktree(&mut self, worktree_path: &Path) -> usize {
        let before = self.idle.len();
        self.idle
            .retain(|entry| entry.key.worktree_path != worktree_path);
        let removed = before.saturating_sub(self.idle.len());
        self.metrics.evictions += removed as u64;
        self.metrics.current_idle = self.idle.len();
        removed
    }

    pub fn evict_expired(&mut self) -> usize {
        let now = Instant::now();
        let ttl = self.ttl;
        let before = self.idle.len();
        self.idle
            .retain(|entry| now.saturating_duration_since(entry.inserted_at) <= ttl);
        let removed = before.saturating_sub(self.idle.len());
        self.metrics.evictions += removed as u64;
        self.metrics.current_idle = self.idle.len();
        removed
    }

    pub fn metrics(&self) -> PoolMetrics {
        self.metrics.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(role: Role, rev: u32, sha: &str, wt: &str) -> WarmSessionKey {
        WarmSessionKey {
            project_id: ProjectId::new("proj-pool").unwrap(),
            role,
            policy_revision: rev,
            base_sha: GitSha::new(sha).unwrap(),
            worktree_path: PathBuf::from(wt),
        }
    }

    #[test]
    fn warm_pool_enforces_exact_isolation_and_evicts_stale_policy_and_ttl() {
        let mut pool = WarmSessionPool::new(2, Duration::from_secs(60));
        let k_be = key(Role::BackEnd, 1, "abcdef1", "wt-be");
        pool.release(k_be.clone(), "session-be-1");

        // Cross-role, policy mismatch, SHA mismatch, and worktree mismatch never hit.
        assert!(
            pool.acquire(&key(Role::FrontEnd, 1, "abcdef1", "wt-be"))
                .is_none()
        );
        assert!(
            pool.acquire(&key(Role::BackEnd, 2, "abcdef1", "wt-be"))
                .is_none()
        );
        assert!(
            pool.acquire(&key(Role::BackEnd, 1, "deadbeef", "wt-be"))
                .is_none()
        );
        assert!(
            pool.acquire(&key(Role::BackEnd, 1, "abcdef1", "wt-other"))
                .is_none()
        );

        // Exact tuple hits.
        assert_eq!(pool.acquire(&k_be), Some("session-be-1"));
        assert_eq!(pool.metrics().hits, 1);

        pool.release(k_be.clone(), "session-be-2");
        assert_eq!(
            pool.evict_for_policy_change(&ProjectId::new("proj-pool").unwrap(), 2),
            1
        );
        assert!(pool.acquire(&k_be).is_none());

        // Zero TTL expires immediately.
        let mut short_pool = WarmSessionPool::new(2, Duration::ZERO);
        short_pool.release(k_be.clone(), "ephemeral");
        std::thread::sleep(Duration::from_millis(2));
        assert!(short_pool.acquire(&k_be).is_none());
    }
}
