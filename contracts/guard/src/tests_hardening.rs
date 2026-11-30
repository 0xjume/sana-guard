//! Per-owner vault cap and storage pruning.
use super::*;
use crate::prune::{HOUR_NS, REQUEST_TTL_NS};
use crate::types::*;
use near_sdk::json_types::U64;
use near_sdk::test_utils::{accounts, VMContextBuilder};
use near_sdk::{env, testing_env, NearToken};

fn setup(deposit_yocto: u128) -> Guard {
    let mut ctx = VMContextBuilder::new();
    ctx.predecessor_account_id(accounts(0))
        .attached_deposit(NearToken::from_yoctonear(deposit_yocto))
        .block_timestamp(5_000 * HOUR_NS)
        .prepaid_gas(near_sdk::Gas::from_tgas(300));
    testing_env!(ctx.build());
    Guard::new(
        "mpc.near".parse().unwrap(),
        1,
        "near-testnet".to_string(),
        accounts(0),
    )
}

fn policy() -> Policy {
    Policy {
        per_tx_limit: vec![],
        daily_cap: vec![],
        programs: vec![],
        max_priority_fee_lamports: U64(1_000_000),
        max_total_priority_fee_lamports: None,
        max_memo_len: 100,
        expires_at_ns: U64(u64::MAX),
        loosen_delay_ns: U64(3_600_000_000_000),
    }
}

fn owner_key() -> [u8; 32] {
    [0x11; 32]
}

fn create_vault(contract: &mut Guard, owner: [u8; 32], vault_byte: u8) {
    let action = owner::OwnerAction::CreateVault {
        owner: bs58::encode(owner).into_string(),
        vault_address: bs58::encode([vault_byte; 32]).into_string(),
        policy: policy(),
    };
    contract.execute_owner_action(owner, action);
}

fn request(hour: u64, created_ns: u64, status: Status, hash_byte: u8) -> SignRequest {
    SignRequest {
        vault_id: 0,
        agent: accounts(1),
        msg_hash: [hash_byte; 32],
        spend: vec![(Mint::Sol, 50)],
        hour,
        status,
        signature: None,
        created_ns,
    }
}

fn seed_bucket(contract: &mut Guard, hour: u64, hash_byte: u8) {
    let vault = contract.vaults.get_mut(&0).unwrap();
    vault.bucket_hashes.insert(hour, vec![[hash_byte; 32]]);
    vault.bucket_spend.insert(hour, vec![(Mint::Sol, 50)]);
    vault.spent_cursor = hour;
}

#[test]
fn default_cap_is_three_and_the_fourth_vault_is_rejected() {
    let mut contract = setup(1);
    let owner = owner_key();
    assert_eq!(contract.get_max_vaults_per_owner(), 3);
    create_vault(&mut contract, owner, 1);
    create_vault(&mut contract, owner, 2);
    create_vault(&mut contract, owner, 3);
    assert_eq!(
        contract.owner_vault_count(bs58::encode(owner).into_string()),
        3
    );
    assert!(contract.vaults.get(&0).is_some());
    assert!(contract.vaults.get(&2).is_some());
}

#[test]
#[should_panic(expected = "SG_E079_OWNER_VAULT_CAP")]
fn fourth_vault_for_one_owner_panics_with_stable_code() {
    let mut contract = setup(1);
    let owner = owner_key();
    create_vault(&mut contract, owner, 1);
    create_vault(&mut contract, owner, 2);
    create_vault(&mut contract, owner, 3);
    create_vault(&mut contract, owner, 4);
}

#[test]
fn lowering_the_cap_keeps_vault_zero() {
    let mut contract = setup(1);
    let owner = owner_key();
    create_vault(&mut contract, owner, 1);
    let path = contract.vaults.get(&0).unwrap().path.clone();
    contract.admin_set_max_vaults_per_owner(1);
    assert_eq!(contract.get_max_vaults_per_owner(), 1);
    let vault = contract.vaults.get(&0).unwrap();
    assert_eq!(vault.path, path);
    assert_eq!(vault.owner, owner);
    assert_eq!(
        contract.owner_vault_count(bs58::encode(owner).into_string()),
        1
    );
}

#[test]
fn create_at_the_lowered_cap_does_not_consume_a_vault_id() {
    let mut contract = setup(1);
    let owner = owner_key();
    create_vault(&mut contract, owner, 1);
    contract.admin_set_max_vaults_per_owner(1);
    let next = contract.next_vault_id;
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        create_vault(&mut contract, owner, 2);
    }));
    assert!(caught.is_err());
    assert_eq!(contract.next_vault_id, next);
    assert!(contract.vaults.get(&1).is_none());
}

#[test]
#[should_panic(expected = "admin only")]
fn non_admin_cannot_set_the_cap() {
    let mut ctx = VMContextBuilder::new();
    ctx.predecessor_account_id(accounts(1))
        .attached_deposit(NearToken::from_yoctonear(1));
    testing_env!(ctx.build());
    let mut contract = Guard::new(
        "mpc.near".parse().unwrap(),
        1,
        "near-testnet".to_string(),
        accounts(0),
    );
    contract.admin_set_max_vaults_per_owner(2);
}

#[test]
#[should_panic(expected = "attach 1 yocto")]
fn set_cap_requires_one_yocto() {
    let mut contract = setup(0);
    contract.admin_set_max_vaults_per_owner(2);
}

#[test]
#[should_panic(expected = "max vaults per owner out of range")]
fn cap_rejects_zero_and_above_the_absolute_max() {
    let mut contract = setup(1);
    contract.admin_set_max_vaults_per_owner(0);
}

#[test]
#[should_panic(expected = "max vaults per owner out of range")]
fn cap_rejects_values_above_64() {
    let mut contract = setup(1);
    contract.admin_set_max_vaults_per_owner(65);
}

#[test]
fn guard_state_still_borsh_roundtrips_with_a_vault() {
    let mut contract = setup(1);
    create_vault(&mut contract, owner_key(), 1);
    // `store::LookupMap` keeps writes in a cache until drop. The Borsh body is
    // only the collection prefix, so the restored map reads the trie.
    let bytes = near_sdk::borsh::to_vec(&contract).unwrap();
    drop(contract);
    let restored: Guard = near_sdk::borsh::from_slice(&bytes).unwrap();
    assert_eq!(restored.next_vault_id, 1);
    assert!(restored.vaults.get(&0).is_some());
    assert_eq!(restored.get_max_vaults_per_owner(), 3);
}

#[test]
fn cleanup_removes_expired_signed_request_but_keeps_the_hash_until_bucket_prune() {
    let mut contract = setup(1);
    create_vault(&mut contract, owner_key(), 1);
    let now_hour = 5_000u64;
    let old_hour = now_hour - (REQUEST_TTL_NS / HOUR_NS) - 1;
    let id = [0xab; 32];
    seed_bucket(&mut contract, old_hour, 0xab);
    contract.requests.insert(
        id,
        request(old_hour, old_hour * HOUR_NS, Status::Signed, 0xab),
    );

    let removed = contract.cleanup(vec![hex::encode(id)]);
    assert_eq!(removed, 1);
    assert!(contract.requests.get(&id).is_none());
    let vault = contract.vaults.get(&0).unwrap();
    let hashes = vault.bucket_hashes.get(&old_hour).unwrap();
    assert!(
        hashes.contains(&[0xab; 32]),
        "hash must survive the 24h window"
    );

    let pruned = contract.prune_buckets(0);
    assert!(pruned >= 1);
    let vault = contract.vaults.get(&0).unwrap();
    assert!(vault.bucket_hashes.get(&old_hour).is_none());
}

#[test]
fn cleanup_leaves_requests_inside_the_hash_window() {
    let mut contract = setup(1);
    create_vault(&mut contract, owner_key(), 1);
    let now_hour = 5_000u64;
    let recent_hour = now_hour - 1;
    let id = [0xcd; 32];
    seed_bucket(&mut contract, recent_hour, 0xcd);
    // created_ns is ancient on purpose: the hour still being inside the
    // replay window is enough to keep the record.
    contract
        .requests
        .insert(id, request(recent_hour, 1, Status::Signed, 0xcd));

    assert_eq!(contract.cleanup(vec![hex::encode(id)]), 0);
    assert!(contract.requests.get(&id).is_some());
    let vault = contract.vaults.get(&0).unwrap();
    assert!(vault
        .bucket_hashes
        .get(&recent_hour)
        .unwrap()
        .contains(&[0xcd; 32]));
}

#[test]
fn cleanup_leaves_requests_younger_than_seven_days() {
    let mut contract = setup(1);
    create_vault(&mut contract, owner_key(), 1);
    let now_hour = 5_000u64;
    let hour = now_hour - 48;
    let created = env::block_timestamp() - 48 * HOUR_NS;
    let id = [0x11; 32];
    seed_bucket(&mut contract, hour, 0x11);
    contract
        .requests
        .insert(id, request(hour, created, Status::Failed, 0x11));

    assert!(hour < crate::prune::oldest_replay_hour(now_hour));
    assert_eq!(contract.cleanup(vec![hex::encode(id)]), 0);
    assert!(contract.requests.get(&id).is_some());
}

#[test]
fn cleanup_releases_expired_pending_reservation_once() {
    let mut contract = setup(1);
    create_vault(&mut contract, owner_key(), 1);
    let now_hour = 5_000u64;
    let old_hour = now_hour - (REQUEST_TTL_NS / HOUR_NS) - 2;
    let id = [0x22; 32];
    seed_bucket(&mut contract, old_hour, 0x22);
    contract.requests.insert(
        id,
        request(old_hour, old_hour * HOUR_NS, Status::Pending, 0x22),
    );

    assert_eq!(contract.cleanup(vec![hex::encode(id)]), 1);
    assert!(contract.requests.get(&id).is_none());
    let vault = contract.vaults.get(&0).unwrap();
    let hashes = vault
        .bucket_hashes
        .get(&old_hour)
        .cloned()
        .unwrap_or_default();
    assert!(!hashes.contains(&[0x22; 32]));
    let spend = vault
        .bucket_spend
        .get(&old_hour)
        .cloned()
        .unwrap_or_default();
    let sol = spend
        .iter()
        .find(|(mint, _)| *mint == Mint::Sol)
        .map(|(_, amount)| *amount)
        .unwrap_or(0);
    assert_eq!(sol, 0);
}

#[test]
fn queue_drain_stops_at_the_first_live_record() {
    let mut contract = setup(1);
    create_vault(&mut contract, owner_key(), 1);
    let now_hour = 5_000u64;
    let old_hour = now_hour - (REQUEST_TTL_NS / HOUR_NS) - 3;
    let old_id = [0x31; 32];
    let live_id = [0x32; 32];
    contract.requests.insert(
        old_id,
        request(old_hour, old_hour * HOUR_NS, Status::Failed, 0x31),
    );
    contract.enqueue_request(old_id);
    contract.requests.insert(
        live_id,
        request(now_hour, now_hour * HOUR_NS, Status::Signed, 0x32),
    );
    contract.enqueue_request(live_id);

    assert_eq!(contract.cleanup(Vec::new()), 1);
    assert!(contract.requests.get(&old_id).is_none());
    assert!(contract.requests.get(&live_id).is_some());

    assert_eq!(contract.cleanup(Vec::new()), 0);
    assert!(contract.requests.get(&live_id).is_some());
}

#[test]
fn prune_keeps_the_oldest_hour_still_inside_the_window() {
    let mut contract = setup(1);
    create_vault(&mut contract, owner_key(), 1);
    let now_hour = 5_000u64;
    let oldest_keep = crate::prune::oldest_replay_hour(now_hour);
    let just_outside = oldest_keep - 1;
    {
        let vault = contract.vaults.get_mut(&0).unwrap();
        vault.bucket_hashes.insert(just_outside, vec![[1u8; 32]]);
        vault.bucket_hashes.insert(oldest_keep, vec![[2u8; 32]]);
        vault
            .bucket_spend
            .insert(just_outside, vec![(Mint::Sol, 1)]);
        vault.spent_cursor = just_outside;
    }
    let pruned = contract.prune_buckets(0);
    assert_eq!(pruned, 1);
    let vault = contract.vaults.get(&0).unwrap();
    assert!(vault.bucket_hashes.get(&just_outside).is_none());
    assert!(vault
        .bucket_hashes
        .get(&oldest_keep)
        .unwrap()
        .contains(&[2u8; 32]));
    assert_eq!(vault.spent_cursor, oldest_keep);
}

#[test]
fn removing_a_request_record_unlocks_contract_storage() {
    let mut contract = setup(1);
    create_vault(&mut contract, owner_key(), 1);
    let now_hour = 5_000u64;
    let old_hour = now_hour - (REQUEST_TTL_NS / HOUR_NS) - 4;
    let id = [0x44; 32];
    contract.requests.insert(
        id,
        request(old_hour, old_hour * HOUR_NS, Status::Failed, 0x44),
    );
    // Flush the cached insert so `storage_usage` sees the staked bytes.
    let bytes = near_sdk::borsh::to_vec(&contract).unwrap();
    drop(contract);
    let mid = env::storage_usage();

    let mut contract: Guard = near_sdk::borsh::from_slice(&bytes).unwrap();
    assert_eq!(contract.cleanup(vec![hex::encode(id)]), 1);
    drop(contract);
    let after = env::storage_usage();
    assert!(
        after < mid,
        "delete must unlock the staked storage ({after} vs {mid})"
    );
}

#[test]
fn cleanup_ignores_garbage_ids_and_rejects_an_unbounded_batch() {
    let mut contract = setup(1);
    assert_eq!(
        contract.cleanup(vec!["zz".to_string(), "abcd".to_string()]),
        0
    );
}

#[test]
#[should_panic(expected = "too many req_ids")]
fn cleanup_rejects_more_than_24_ids() {
    let mut contract = setup(1);
    let ids = (0..25).map(|i| format!("{i:064x}")).collect();
    contract.cleanup(ids);
}

#[test]
fn prune_buckets_on_a_missing_vault_is_a_noop() {
    let mut contract = setup(1);
    assert_eq!(contract.prune_buckets(9), 0);
}
