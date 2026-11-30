//! Per-owner vault cap (audit O2).
//!
//! This value is **not** a field of [`crate::Guard`]. The Borsh layout of the
//! contract state deployed on `guard.djume.testnet` stays unchanged, so the new
//! code can be installed with a code-only upgrade and no `migrate` call. A
//! missing key reads as [`DEFAULT_MAX_VAULTS_PER_OWNER`].
//!
//! Existing vaults are never deleted when the cap changes. `owner_vault_count`
//! is the number of CreateVault attempts for that owner (a failed MPC
//! verification does not decrement it). CreateVault panics with
//! `SG_E079_OWNER_VAULT_CAP` once that count has reached the cap. Vault 0 and
//! any other vault already stored remain usable.

use near_sdk::env;

/// Used when the admin has not called `admin_set_max_vaults_per_owner`.
/// High enough that the historical two-vault unit tests still pass, and low
/// enough that one owner cannot mint an unbounded number of 0.5 NEAR vaults.
pub const DEFAULT_MAX_VAULTS_PER_OWNER: u32 = 3;
pub const MIN_MAX_VAULTS_PER_OWNER: u32 = 1;
pub const ABSOLUTE_MAX_VAULTS_PER_OWNER: u32 = 64;

const MAX_VAULTS_PER_OWNER_KEY: &[u8] = b"sg_max_vaults_per_owner_v1";

pub fn max_vaults_per_owner() -> u32 {
    match env::storage_read(MAX_VAULTS_PER_OWNER_KEY) {
        None => DEFAULT_MAX_VAULTS_PER_OWNER,
        Some(bytes) => decode_cap(&bytes),
    }
}

pub fn set_max_vaults_per_owner(max_vaults: u32) {
    if !(MIN_MAX_VAULTS_PER_OWNER..=ABSOLUTE_MAX_VAULTS_PER_OWNER).contains(&max_vaults) {
        env::panic_str("max vaults per owner out of range");
    }
    let _ = env::storage_write(MAX_VAULTS_PER_OWNER_KEY, &max_vaults.to_le_bytes());
}

fn decode_cap(bytes: &[u8]) -> u32 {
    let Ok(arr) = <[u8; 4]>::try_from(bytes) else {
        env::panic_str("corrupt max vaults per owner");
    };
    let value = u32::from_le_bytes(arr);
    if !(MIN_MAX_VAULTS_PER_OWNER..=ABSOLUTE_MAX_VAULTS_PER_OWNER).contains(&value) {
        env::panic_str("corrupt max vaults per owner");
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use near_sdk::test_utils::VMContextBuilder;
    use near_sdk::testing_env;

    fn env() {
        testing_env!(VMContextBuilder::new().build());
    }

    #[test]
    fn missing_key_uses_the_default() {
        env();
        assert_eq!(max_vaults_per_owner(), DEFAULT_MAX_VAULTS_PER_OWNER);
    }

    #[test]
    #[should_panic(expected = "corrupt max vaults per owner")]
    fn short_key_fails_closed() {
        env();
        let _ = env::storage_write(MAX_VAULTS_PER_OWNER_KEY, &[1, 2, 3]);
        let _ = max_vaults_per_owner();
    }
}
