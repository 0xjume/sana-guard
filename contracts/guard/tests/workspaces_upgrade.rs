//! Code-only upgrade from the wasm built at current `main` (the bytes in
//! `fixtures/guard-main.wasm`, produced before this change). No `migrate` call.
//! Vault 0 and the owner nonce must still read back, and the new cap must
//! apply without deleting that vault.
mod common;

use common::{admin_message, guard_and_mock_wasm, json_u64, sign, VAULT_B58};
use ed25519_dalek::SigningKey;
use near_workspaces::types::NearToken;
use serde_json::json;

const OLD_WASM: &[u8] = include_bytes!("fixtures/guard-main.wasm");

const COMPUTE_BUDGET_B58: &str = "ComputeBudget111111111111111111111111111111";

fn policy() -> serde_json::Value {
    json!({
        "per_tx_limit": [["Sol", "1000000000"]],
        "daily_cap": [["Sol", "10000000000"]],
        "programs": ["11111111111111111111111111111111", COMPUTE_BUDGET_B58],
        "max_priority_fee_lamports": "1",
        "max_total_priority_fee_lamports": "1000000",
        "max_memo_len": 64,
        "expires_at_ns": "18446744073709551615",
        "loosen_delay_ns": "3600000000000",
    })
}

#[tokio::test]
async fn code_only_upgrade_from_main_wasm_keeps_vault_zero(
) -> Result<(), Box<dyn std::error::Error>> {
    let (new_wasm, mock_wasm) = guard_and_mock_wasm();
    assert_ne!(
        OLD_WASM,
        new_wasm.as_slice(),
        "fixture must be the pre-change main wasm, not the wasm this branch builds"
    );

    let worker = near_workspaces::sandbox().await?;
    let mpc = worker.dev_deploy(&mock_wasm).await?;
    mpc.call("new").max_gas().transact().await?.into_result()?;

    let guard = worker.dev_deploy(OLD_WASM).await?;
    guard
        .call("new")
        .args_json(json!({
            "mpc_contract": mpc.id(),
            "mpc_domain_id": 1,
            "network_tag": common::NETWORK,
            "admin": guard.id(),
        }))
        .max_gas()
        .transact()
        .await?
        .into_result()?;

    let key = SigningKey::from_bytes(&[7u8; 32]);
    let owner_b58 = bs58::encode(key.verifying_key().as_bytes()).into_string();
    let create = admin_message(
        guard.id().as_ref(),
        None,
        1,
        json!({
            "type": "CreateVault",
            "owner": owner_b58,
            "vault_address": VAULT_B58,
            "policy": policy(),
        }),
    );
    guard
        .call("owner_action")
        .args_json(json!({ "msg": create, "sig": sign(&key, &create) }))
        .deposit(NearToken::from_near(1))
        .max_gas()
        .transact()
        .await?
        .into_result()?;

    let before: serde_json::Value = guard
        .view("get_vault")
        .args_json(json!({ "vault_id": 0 }))
        .await?
        .json()?;
    assert_eq!(before["state"], "Active");
    assert_eq!(before["path"], format!("vault/{owner_b58}/0"));
    let nonce_before = json_u64(
        &guard
            .view("owner_nonce")
            .args_json(json!({ "owner_b58": owner_b58 }))
            .await?
            .json()?,
    );
    assert_eq!(nonce_before, 1);

    // Code-only: replace the wasm. Do not call migrate.
    guard.as_account().deploy(&new_wasm).await?.into_result()?;

    let after: serde_json::Value = guard
        .view("get_vault")
        .args_json(json!({ "vault_id": 0 }))
        .await?
        .json()?;
    assert_eq!(after["owner"], before["owner"]);
    assert_eq!(after["vault_address"], before["vault_address"]);
    assert_eq!(after["path"], before["path"]);
    assert_eq!(after["state"], "Active");
    assert_eq!(after["paused"], false);

    let nonce_after = json_u64(
        &guard
            .view("owner_nonce")
            .args_json(json!({ "owner_b58": owner_b58 }))
            .await?
            .json()?,
    );
    assert_eq!(nonce_after, 1);

    let count = json_u64(
        &guard
            .view("owner_vault_count")
            .args_json(json!({ "owner_b58": owner_b58 }))
            .await?
            .json()?,
    );
    assert_eq!(count, 1);

    // The new key is absent on upgraded state, so the default cap applies.
    let cap = json_u64(&guard.view("get_max_vaults_per_owner").await?.json()?);
    assert_eq!(cap, 3);

    guard
        .call("admin_set_max_vaults_per_owner")
        .args_json(json!({ "max_vaults": 1 }))
        .deposit(NearToken::from_yoctonear(1))
        .max_gas()
        .transact()
        .await?
        .into_result()?;

    let still: serde_json::Value = guard
        .view("get_vault")
        .args_json(json!({ "vault_id": 0 }))
        .await?
        .json()?;
    assert_eq!(still["state"], "Active");
    assert_eq!(still["path"], before["path"]);

    let second = admin_message(
        guard.id().as_ref(),
        None,
        2,
        json!({
            "type": "CreateVault",
            "owner": owner_b58,
            "vault_address": VAULT_B58,
            "policy": policy(),
        }),
    );
    let rejected = guard
        .call("owner_action")
        .args_json(json!({ "msg": second, "sig": sign(&key, &second) }))
        .deposit(NearToken::from_near(1))
        .max_gas()
        .transact()
        .await?;
    assert!(rejected.is_failure());
    let err = format!("{:?}", rejected.into_result().unwrap_err());
    assert!(
        err.contains("SG_E079_OWNER_VAULT_CAP"),
        "upgraded code must enforce the cap, got {err}"
    );

    let final_vault: serde_json::Value = guard
        .view("get_vault")
        .args_json(json!({ "vault_id": 0 }))
        .await?
        .json()?;
    assert_eq!(final_vault["state"], "Active");
    assert!(guard
        .view("get_vault")
        .args_json(json!({ "vault_id": 1 }))
        .await?
        .json::<serde_json::Value>()?
        .is_null());
    Ok(())
}
