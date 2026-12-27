//! Bundled Cashu wallet powered by `cdk` + `cdk-sqlite`.
//!
//! Stores its SQLite database at `<llm_home>/cashu-wallet.sqlite` and its 64-byte
//! seed at `<llm_home>/cashu-seed` (mode 0600 on Unix). Used automatically when
//! `LLM_CASHU_COMMAND` is unset.

use cdk::Amount;
use cdk::amount::SplitTarget;
use cdk::nuts::{CurrencyUnit, PaymentMethod, Token};
use cdk::wallet::{ReceiveOptions, SendOptions, Wallet};
use cdk_sqlite::WalletSqliteDatabase;
use mcp_open_access::core::Redacted;
use rand::RngCore;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

pub const DEFAULT_CASHU_MINT: &str = "https://mint.minibits.cash/Bitcoin";

fn seed_path(llm_home: &Path) -> PathBuf {
    llm_home.join("cashu-seed")
}

fn db_path(llm_home: &Path) -> PathBuf {
    llm_home.join("cashu-wallet.sqlite")
}

fn load_or_create_seed(llm_home: &Path) -> Result<[u8; 64], String> {
    std::fs::create_dir_all(llm_home)
        .map_err(|e| format!("Could not create {}: {e}", llm_home.display()))?;
    let path = seed_path(llm_home);
    if let Ok(bytes) = std::fs::read(&path) {
        if bytes.len() == 64 {
            let mut seed = [0u8; 64];
            seed.copy_from_slice(&bytes);
            return Ok(seed);
        }
    }
    let mut seed = [0u8; 64];
    rand::rngs::OsRng.fill_bytes(&mut seed);
    std::fs::write(&path, seed).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(seed)
}

async fn open_wallet(llm_home: &Path, mint_url: &str) -> Result<Wallet, String> {
    let seed = load_or_create_seed(llm_home)?;
    let db = WalletSqliteDatabase::new(db_path(llm_home))
        .await
        .map_err(|e| format!("Could not open Cashu wallet DB: {e}"))?;
    Wallet::new(mint_url, CurrencyUnit::Sat, Arc::new(db), seed, None)
        .map_err(|e| format!("Could not initialize Cashu wallet for {mint_url}: {e}"))
}

/// Return the satoshi balance of the bundled Cashu wallet for `mint_url`.
pub async fn balance(llm_home: &Path, mint_url: &str) -> Result<u64, String> {
    let wallet = open_wallet(llm_home, mint_url).await?;
    let amt = wallet
        .total_balance()
        .await
        .map_err(|e| format!("Could not read Cashu balance: {e}"))?;
    Ok(u64::from(amt))
}

/// Create a Cashu token for `amount_sats` from the bundled wallet on `mint_url`.
pub async fn send(
    llm_home: &Path,
    mint_url: &str,
    amount_sats: u64,
) -> Result<Redacted<String>, String> {
    let wallet = open_wallet(llm_home, mint_url).await?;
    let bal = wallet
        .total_balance()
        .await
        .map_err(|e| format!("Could not read Cashu balance: {e}"))?;
    let bal_sats = u64::from(bal);
    if bal_sats < amount_sats {
        return Err(format!(
            "Bundled Cashu wallet has {bal_sats} sats on {mint_url} (need {amount_sats}). Fund it with: llm agent cashu deposit 100  or  llm agent cashu receive <token>"
        ));
    }
    let prepared = wallet
        .prepare_send(Amount::from(amount_sats), SendOptions::default())
        .await
        .map_err(|e| format!("Cashu prepare_send failed: {e}"))?;
    let token = prepared
        .confirm(None)
        .await
        .map_err(|e| format!("Cashu send failed: {e}"))?;
    Ok(Redacted::new(token.to_string()))
}

/// Request a Lightning mint quote (`(quote_id, bolt11_invoice)`) to fund the bundled wallet.
pub async fn mint_quote(
    llm_home: &Path,
    mint_url: &str,
    amount_sats: u64,
) -> Result<(String, String), String> {
    let wallet = open_wallet(llm_home, mint_url).await?;
    let quote = wallet
        .mint_quote(
            PaymentMethod::BOLT11,
            Some(Amount::from(amount_sats)),
            None,
            None,
        )
        .await
        .map_err(|e| format!("Mint quote failed: {e}"))?;
    Ok((quote.id, quote.request))
}

/// Claim proofs for a paid Lightning mint quote, returning sats minted.
pub async fn mint_claim(llm_home: &Path, mint_url: &str, quote_id: &str) -> Result<u64, String> {
    let wallet = open_wallet(llm_home, mint_url).await?;
    let proofs = wallet
        .mint(quote_id, SplitTarget::default(), None)
        .await
        .map_err(|e| format!("Mint claim failed: {e}"))?;
    let total: u64 = proofs.iter().map(|p| u64::from(p.amount)).sum();
    Ok(total)
}

/// Receive an encoded `cashuA`/`cashuB` token into the bundled wallet, returning `(mint_url, sats)`.
pub async fn receive(llm_home: &Path, encoded_token: &str) -> Result<(String, u64), String> {
    let trimmed = encoded_token.trim();
    let token = Token::from_str(trimmed).map_err(|e| format!("Invalid Cashu token: {e}"))?;
    let mint_url = token
        .mint_url()
        .map_err(|e| format!("Could not read mint URL from token: {e}"))?
        .to_string();
    let wallet = open_wallet(llm_home, &mint_url).await?;
    let amt = wallet
        .receive(trimmed, ReceiveOptions::default())
        .await
        .map_err(|e| format!("Cashu receive failed: {e}"))?;
    Ok((mint_url, u64::from(amt)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bundled_wallet_initializes_with_zero_balance() {
        let dir =
            std::env::temp_dir().join(format!("llm-cashu-wallet-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bal = balance(&dir, DEFAULT_CASHU_MINT).await.unwrap();
        assert_eq!(bal, 0);
        assert!(dir.join("cashu-seed").exists());
        assert!(dir.join("cashu-wallet.sqlite").exists());
        let err = send(&dir, DEFAULT_CASHU_MINT, 2).await.unwrap_err();
        assert!(err.contains("Bundled Cashu wallet has 0 sats"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
