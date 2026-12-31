//! Hardware dispatch and the full AES-256-GCM operation belong to ring.
use super::Error;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};

pub(super) struct Key(LessSafeKey);

impl Key {
    pub fn new(key: &[u8; 32]) -> Result<Self, Error> {
        let key = UnboundKey::new(&AES_256_GCM, key).map_err(|_| Error::Authentication)?;
        Ok(Self(LessSafeKey::new(key)))
    }

    pub fn seal(
        &self,
        nonce: [u8; 12],
        header: &[u8],
        body: &mut [u8],
    ) -> Result<ring::aead::Tag, Error> {
        // Sender owns the path counters, direction bit and exhaustion check.
        self.0
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(header),
                body,
            )
            .map_err(|_| Error::Authentication)
    }

    pub fn open(&self, nonce: [u8; 12], header: &[u8], body: &mut [u8]) -> Result<usize, Error> {
        self.0
            .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(header), body)
            .map(|plain| plain.len())
            .map_err(|_| Error::Authentication)
    }
}
