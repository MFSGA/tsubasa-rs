//! Offline password-key derivation for the documented Wire v2 KDF.
//! Uses a memory-hard standard library primitive. No password recovery,
//! network handshakes, secret persistence or traffic forwarding.
use argon2::{Algorithm, Argon2, Params, Version};
use zeroize::Zeroizing;

pub fn derive_psk(password: &[u8]) -> Result<Zeroizing<[u8; 32]>, argon2::Error> {
    let params = Params::new(64 * 1024, 3, 4, Some(32))?;
    let kdf = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    kdf.hash_password_into(password, b"tsubasa-psk-v1\0\0", &mut *key)?;
    Ok(key)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_reference_kdf_vector() {
        // Upstream crypto/kdf_test.go v314.03 publishes independent
        // Argon2id test values. Password below is a public test fixture.
        let actual = derive_psk(b"correct horse battery staple").unwrap();
        let hex = actual
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        assert_eq!(
            hex,
            "8399691072253d01966fddf6e7a364238da74e0d49f9415531ba12dea590ef75"
        );
    }
}
