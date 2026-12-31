//! Portable backend for builds without the native packet library.
use super::Error;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, Tag, aead::AeadInPlace};

pub(super) struct Key(Aes256Gcm);

impl Key {
    pub fn new(key: &[u8; 32]) -> Result<Self, Error> {
        Aes256Gcm::new_from_slice(key)
            .map(Self)
            .map_err(|_| Error::Authentication)
    }

    pub fn seal(&self, nonce: [u8; 12], header: &[u8], body: &mut [u8]) -> Result<Tag, Error> {
        self.0
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), header, body)
            .map_err(|_| Error::Authentication)
    }

    pub fn open(&self, nonce: [u8; 12], header: &[u8], body: &mut [u8]) -> Result<usize, Error> {
        let (body, tag) = body.split_last_chunk_mut::<16>().ok_or(Error::Bounds)?;
        self.0
            .decrypt_in_place_detached(
                Nonce::from_slice(&nonce),
                header,
                body,
                Tag::from_slice(tag),
            )
            .map_err(|_| Error::Authentication)?;
        Ok(body.len())
    }
}
