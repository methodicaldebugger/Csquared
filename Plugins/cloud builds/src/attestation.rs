//! HMAC-SHA256 worker attestations. This is a shared-secret MAC, not a
//! public-key signature; use a KMS-backed asymmetric signer for public trust.
use hmac::{Hmac, Mac};
use sha2::Sha256;
use serde::{Deserialize, Serialize};
type HmacSha256 = Hmac<Sha256>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildAttestation {
    pub schema_version: u32,
    pub build_key: String,
    pub artifact_sha256: String,
    pub worker_id: String,
    pub toolchain: String,
    pub completed_unix_seconds: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignedAttestation { pub attestation: BuildAttestation, pub hmac_sha256: String }

pub fn sign(attestation: BuildAttestation, secret: &[u8]) -> Result<SignedAttestation, String> {
    if secret.len() < 32 { return Err("Attestation secret must contain at least 32 bytes".into()); }
    let bytes = serde_json::to_vec(&attestation).map_err(|e| e.to_string())?;
    let mut mac = HmacSha256::new_from_slice(secret).map_err(|e| e.to_string())?;
    mac.update(&bytes);
    Ok(SignedAttestation { attestation, hmac_sha256: hex::encode(mac.finalize().into_bytes()) })
}

pub fn verify(signed: &SignedAttestation, secret: &[u8]) -> Result<(), String> {
    if secret.len() < 32 { return Err("Attestation secret must contain at least 32 bytes".into()); }
    let bytes = serde_json::to_vec(&signed.attestation).map_err(|e| e.to_string())?;
    let signature = hex::decode(&signed.hmac_sha256).map_err(|e| e.to_string())?;
    let mut mac = HmacSha256::new_from_slice(secret).map_err(|e| e.to_string())?;
    mac.update(&bytes);
    mac.verify_slice(&signature).map_err(|_| "Build attestation verification failed".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_attestation_verifies_and_detects_tampering() {
        let secret = [7u8; 32];
        let value = BuildAttestation { schema_version: 1, build_key: "build".into(), artifact_sha256: "abc".into(),
            worker_id: "worker".into(), toolchain: "clang".into(), completed_unix_seconds: 1 };
        let mut signed = sign(value, &secret).unwrap();
        assert!(verify(&signed, &secret).is_ok());
        signed.attestation.worker_id = "attacker".into();
        assert!(verify(&signed, &secret).is_err());
    }
}
