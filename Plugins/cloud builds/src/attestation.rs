//! Ed25519 build attestations. Workers sign with a private 32-byte seed;
//! clients verify with the public key. Private keys must never be sent to clients.
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttestedArtifact {
    pub name: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildAttestation {
    pub schema_version: u32,
    pub build_key: String,
    /// Retained for compatibility; equals the first artifact digest.
    pub artifact_sha256: String,
    #[serde(default)]
    pub artifacts: Vec<AttestedArtifact>,
    pub worker_id: String,
    pub toolchain: String,
    pub cache_hit: bool,
    pub completed_unix_seconds: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignedAttestation {
    pub attestation: BuildAttestation,
    pub public_key_ed25519: String,
    pub signature_ed25519: String,
}

fn decode_key(input: &[u8]) -> Result<Vec<u8>, String> {
    if input.len() == 32 { return Ok(input.to_vec()); }
    let text = std::str::from_utf8(input).map_err(|_| "Key must be 32 raw bytes or 64 hexadecimal characters")?;
    let decoded = hex::decode(text).map_err(|_| "Key must be 32 raw bytes or 64 hexadecimal characters")?;
    if decoded.len() != 32 { return Err("Ed25519 key must be exactly 32 bytes".into()); }
    Ok(decoded)
}

pub fn public_key_hex(private_seed: &[u8]) -> Result<String, String> {
    let seed = decode_key(private_seed)?;
    let seed: [u8; 32] = seed.try_into().map_err(|_| "Invalid Ed25519 private seed")?;
    Ok(hex::encode(SigningKey::from_bytes(&seed).verifying_key().to_bytes()))
}

pub fn sign(attestation: BuildAttestation, private_seed: &[u8]) -> Result<SignedAttestation, String> {
    let seed = decode_key(private_seed)?;
    let seed: [u8; 32] = seed.try_into().map_err(|_| "Invalid Ed25519 private seed")?;
    let key = SigningKey::from_bytes(&seed);
    let bytes = serde_json::to_vec(&attestation).map_err(|e| e.to_string())?;
    let signature = key.sign(&bytes);
    Ok(SignedAttestation {
        attestation,
        public_key_ed25519: hex::encode(key.verifying_key().to_bytes()),
        signature_ed25519: hex::encode(signature.to_bytes()),
    })
}

pub fn verify(signed: &SignedAttestation, trusted_public_key: &[u8]) -> Result<(), String> {
    let public = decode_key(trusted_public_key)?;
    let public: [u8; 32] = public.try_into().map_err(|_| "Invalid Ed25519 public key")?;
    let key = VerifyingKey::from_bytes(&public).map_err(|e| e.to_string())?;
    let embedded = hex::decode(&signed.public_key_ed25519).map_err(|e| e.to_string())?;
    let expected_public = key.to_bytes();
    if embedded.as_slice() != expected_public.as_slice() { return Err("Attestation signer does not match the configured trusted public key".into()); }
    let signature_bytes = hex::decode(&signed.signature_ed25519).map_err(|e| e.to_string())?;
    let signature = Signature::from_slice(&signature_bytes).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec(&signed.attestation).map_err(|e| e.to_string())?;
    key.verify_strict(&bytes, &signature).map_err(|_| "Ed25519 build attestation verification failed".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_key_signature_verifies_all_artifacts_and_detects_tampering() {
        let seed = [7u8; 32];
        let value = BuildAttestation { schema_version: 2, build_key: "build".into(), artifact_sha256: "abc".into(),
            artifacts: vec![AttestedArtifact { name: "one".into(), sha256: "abc".into() }, AttestedArtifact { name: "two".into(), sha256: "def".into() }],
            worker_id: "worker".into(), toolchain: "clang".into(), cache_hit: false, completed_unix_seconds: 1 };
        let mut signed = sign(value, &seed).unwrap();
        let public = hex::decode(&signed.public_key_ed25519).unwrap();
        assert!(verify(&signed, &public).is_ok());
        signed.attestation.worker_id = "attacker".into();
        assert!(verify(&signed, &public).is_err());
    }
}
