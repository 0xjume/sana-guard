//! Bounded pruning for rolling-24h buckets and sign-request records (audit O1).
//!
//! Message-hash replay protection is the last 24 hourly buckets (`hour_offset`
//! `0..24` in `process_sign_request`). A bucket is eligible only when its hour
//! is strictly older than that window. A request record is eligible only when
//! it is at least 7 days old **and** its hour is outside that same window.
//! Pending records in that set release their reservation before the record is
//! deleted, so a stuck reservation cannot outlive the request. Nothing inside
//! either window is deleted, so `SG_E059` / `SG_E060` still fire for a replay
//! that policy still treats as a duplicate.
//!
//! `requests` is a `LookupMap` and cannot be scanned. New ids are appended to
//! a side queue under its own storage prefix (not part of the `Guard` Borsh
//! state). `request_sign` drains a bounded prefix of that queue. Records
//! created before this code shipped are removed by `cleanup(req_ids)`.
//!
//! Storage for these maps is staked by the contract account. `remove` deletes
//! the trie keys, which unlocks that stake back to the contract. No user
//! deposit is refunded, because callers attached none for the request record.

use crate::types::{SignRequest, Status};
use crate::Guard;
use near_sdk::env;

pub const HOUR_NS: u64 = 3_600_000_000_000;
/// Matches the `0..24` scan in `process_sign_request`.
pub const HASH_WINDOW_HOURS: u64 = 24;
pub const MAX_PRUNE_STEPS: u32 = 24;
/// Opportunistic request deletes inside one `request_sign`. Kept smaller than
/// the bucket walk so the gas check still sees the MPC reservation.
pub const REQUESTS_PER_SIGN: u32 = 8;
pub const REQUEST_TTL_NS: u64 = 7 * 24 * HOUR_NS;
/// `spent_cursor == 0` means "never pruned". Hour 0 is 1970, and this
/// deployment's buckets start in 2026, so the first walk begins 180 days
/// back instead of at the epoch. Hours older than that lookback are not
/// visited; none exist on the live contract.
pub const PRUNE_LOOKBACK_HOURS: u64 = 24 * 180;

const REQ_Q_HEAD: &[u8] = b"sg_req_q_head_v1";
const REQ_Q_TAIL: &[u8] = b"sg_req_q_tail_v1";
const REQ_Q_ITEM_PREFIX: &[u8] = b"sg_req_q_item_v1/";

/// Oldest hour that the duplicate-hash check still reads.
pub fn oldest_replay_hour(now_hour: u64) -> u64 {
    now_hour.saturating_sub(HASH_WINDOW_HOURS - 1)
}

impl Guard {
    pub(crate) fn enqueue_request(&mut self, req_id: [u8; 32]) {
        let tail = read_u64(REQ_Q_TAIL);
        let _ = env::storage_write(&request_queue_key(tail), &req_id);
        write_u64(REQ_Q_TAIL, tail.saturating_add(1));
    }

    /// Deletes up to `limit` expired request records from the front of the
    /// queue. Stops at the first record that is still inside a replay window.
    pub(crate) fn prune_queued_requests(&mut self, limit: u32) -> u32 {
        let now = env::block_timestamp();
        let now_hour = now / HOUR_NS;
        let mut head = read_u64(REQ_Q_HEAD);
        let tail = read_u64(REQ_Q_TAIL);
        let mut removed = 0u32;
        let mut steps = 0u32;
        while head < tail && steps < limit {
            steps += 1;
            let key = request_queue_key(head);
            let Some(bytes) = env::storage_read(&key) else {
                head += 1;
                continue;
            };
            let Ok(id) = <[u8; 32]>::try_from(bytes.as_slice()) else {
                let _ = env::storage_remove(&key);
                head += 1;
                continue;
            };
            let Some(req) = self.requests.get(&id).cloned() else {
                let _ = env::storage_remove(&key);
                head += 1;
                continue;
            };
            if !request_is_pruneable(&req, now, now_hour) {
                break;
            }
            self.delete_pruneable_request(id, &req);
            let _ = env::storage_remove(&key);
            head += 1;
            removed += 1;
        }
        write_u64(REQ_Q_HEAD, head);
        removed
    }

    /// Anyone-callable. Drains up to [`MAX_PRUNE_STEPS`] queued records, then
    /// considers `req_ids` (also at most [`MAX_PRUNE_STEPS`] entries). Ids
    /// still inside the 7-day TTL or the 24h hash window are left stored.
    pub(crate) fn cleanup_requests(&mut self, req_ids: Vec<String>) -> u32 {
        if req_ids.len() > MAX_PRUNE_STEPS as usize {
            env::panic_str("too many req_ids");
        }
        let mut removed = self.prune_queued_requests(MAX_PRUNE_STEPS);
        let now = env::block_timestamp();
        let now_hour = now / HOUR_NS;
        for hex_id in req_ids {
            let Ok(bytes) = hex::decode(hex_id) else {
                continue;
            };
            let Ok(id) = <[u8; 32]>::try_from(bytes.as_slice()) else {
                continue;
            };
            let Some(req) = self.requests.get(&id).cloned() else {
                continue;
            };
            if !request_is_pruneable(&req, now, now_hour) {
                continue;
            }
            self.delete_pruneable_request(id, &req);
            removed += 1;
        }
        removed
    }

    /// Anyone-callable. Walks at most [`MAX_PRUNE_STEPS`] hours, from
    /// `spent_cursor`, that are strictly older than the hash window.
    pub(crate) fn prune_expired_buckets(&mut self, vault_id: u32) -> u32 {
        let Some(vault) = self.vaults.get_mut(&vault_id) else {
            return 0;
        };
        let now_hour = env::block_timestamp() / HOUR_NS;
        let oldest_keep = oldest_replay_hour(now_hour);
        let mut cursor = vault.spent_cursor;
        if cursor == 0 {
            cursor = now_hour.saturating_sub(PRUNE_LOOKBACK_HOURS);
        }
        if cursor >= oldest_keep {
            vault.spent_cursor = oldest_keep;
            return 0;
        }
        let mut pruned = 0u32;
        let mut steps = 0u32;
        while cursor < oldest_keep && steps < MAX_PRUNE_STEPS {
            let removed_hash = vault.bucket_hashes.remove(&cursor).is_some();
            let removed_spend = vault.bucket_spend.remove(&cursor).is_some();
            if removed_hash || removed_spend {
                pruned += 1;
            }
            cursor += 1;
            steps += 1;
        }
        vault.spent_cursor = cursor;
        pruned
    }

    fn delete_pruneable_request(&mut self, id: [u8; 32], req: &SignRequest) {
        if matches!(req.status, Status::Pending) {
            // The receipt that would call `on_signed` cannot still be live
            // after 7 days. Release so the reserved spend does not sit in an
            // old bucket. The hour is outside the hash window, so dropping
            // the hash cannot admit a replay the 24h check would still reject.
            self.release_reservation(req);
        }
        self.requests.remove(&id);
    }
}

fn request_is_pruneable(req: &SignRequest, now_ns: u64, now_hour: u64) -> bool {
    if req.hour >= oldest_replay_hour(now_hour) {
        return false;
    }
    now_ns.saturating_sub(req.created_ns) >= REQUEST_TTL_NS
}

fn request_queue_key(index: u64) -> Vec<u8> {
    let mut key = Vec::with_capacity(REQ_Q_ITEM_PREFIX.len() + 8);
    key.extend_from_slice(REQ_Q_ITEM_PREFIX);
    key.extend_from_slice(&index.to_le_bytes());
    key
}

fn read_u64(key: &[u8]) -> u64 {
    let Some(bytes) = env::storage_read(key) else {
        return 0;
    };
    let Ok(arr) = <[u8; 8]>::try_from(bytes.as_slice()) else {
        env::panic_str("corrupt prune cursor");
    };
    u64::from_le_bytes(arr)
}

fn write_u64(key: &[u8], value: u64) {
    let _ = env::storage_write(key, &value.to_le_bytes());
}
