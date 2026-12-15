// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Each box lives inside a signed group version. Neither the KEM nor a valid
//! column tag grants membership. Both directions also check the verified chain.

use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    hkdf::{HKDF_SHA256, Salt},
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use vapor_device::{BoxKey, DeviceId, Hash, SealedBox, SignKey, Signature};
use x_wing::{
    CIPHERTEXT_SIZE, Ciphertext, DecapsulationKeyRejectNonContrib, Decapsulator, Encapsulate,
    EncapsulationKey, KeyExport, KeyInit, TryDecapsulate,
};
use zeroize::{Zeroize, Zeroizing};

pub(super) const INVALID: &str = "The sealed record could not be authenticated.";
pub(super) type Secret = Zeroizing<[u8; 32]>;

pub(super) fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, String> {
    let mut bytes = Zeroizing::new([0u8; N]);
    SystemRandom::new()
        .fill(&mut bytes[..])
        .map_err(|_| "Randomness unavailable.")?;
    Ok(bytes)
}

pub(super) fn derive(source: &[u8], info: &[u8]) -> Result<Secret, String> {
    let mut key = Zeroizing::new([0u8; 32]);
    Salt::new(HKDF_SHA256, b"vapor.personal-sync.hkdf.v1")
        .extract(source)
        .expand(&[info], &AES_256_GCM)
        .map_err(|_| INVALID)?
        .fill(&mut key[..])
        .map_err(|_| INVALID)?;
    Ok(key)
}

fn aead(key: &Secret) -> Result<LessSafeKey, String> {
    Ok(LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &key[..]).map_err(|_| INVALID)?,
    ))
}

pub(super) fn encrypt(key: &Secret, context: &[u8], clear: &[u8]) -> Result<Vec<u8>, String> {
    let nonce = *random::<12>()?;
    let mut data = Zeroizing::new(clear.to_vec());
    aead(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(context),
            &mut *data,
        )
        .map_err(|_| INVALID)?;
    Ok([&nonce[..], &data].concat())
}

pub(super) fn decrypt(
    key: &Secret,
    context: &[u8],
    cipher: &[u8],
) -> Result<Zeroizing<Vec<u8>>, String> {
    let (nonce, rest) = cipher.split_first_chunk::<12>().ok_or(INVALID)?;
    let mut data = Zeroizing::new(rest.to_vec());
    let n = aead(key)?
        .open_in_place(
            Nonce::assume_unique_for_key(*nonce),
            Aad::from(context),
            &mut data,
        )
        .map_err(|_| INVALID)?
        .len();
    data.truncate(n);
    Ok(data)
}

/// Independently generated signing and KEM seeds belong to one installation.
/// Keep them in the device's private credential store. A restored database
/// alone cannot impersonate the original writer.
pub struct DeviceKeys {
    signer: Ed25519KeyPair,
    recipient: DecapsulationKeyRejectNonContrib,
}

impl DeviceKeys {
    pub fn from_seeds(sign: &[u8; 32], recipient: &[u8; 32]) -> Result<Self, String> {
        if sign == recipient {
            return Err(INVALID.into());
        }
        Ok(Self {
            signer: Ed25519KeyPair::from_seed_unchecked(sign).map_err(|_| INVALID)?,
            recipient: DecapsulationKeyRejectNonContrib::new(recipient.into()),
        })
    }

    pub fn sign_key(&self) -> SignKey {
        SignKey(
            self.signer
                .public_key()
                .as_ref()
                .try_into()
                .expect("Ed25519 public key"),
        )
    }

    pub fn box_key(&self) -> BoxKey {
        BoxKey::xwing(self.recipient.encapsulation_key().to_bytes().into())
    }

    pub fn device(&self) -> DeviceId {
        DeviceId::from_keys(&self.sign_key(), &self.box_key())
    }

    pub(super) fn sign(&self, bytes: &[u8]) -> Signature {
        Signature(
            self.signer
                .sign(bytes)
                .as_ref()
                .try_into()
                .expect("Ed25519 signature"),
        )
    }

    pub(super) fn unbox(
        &self,
        context: &[u8],
        boxed: &SealedBox,
        commitment: Hash,
    ) -> Result<Secret, String> {
        if boxed.0.len() != CIPHERTEXT_SIZE + 12 + 32 + 16 {
            return Err(INVALID.into());
        }
        let (ct, wrapped) = boxed.0.split_at(CIPHERTEXT_SIZE);
        let ct = Ciphertext::try_from(ct).map_err(|_| INVALID)?;
        let mut shared = self.recipient.try_decapsulate(&ct).map_err(|_| INVALID)?;
        let wrapping = derive(shared.as_slice(), context);
        shared.as_mut_slice().zeroize();
        let plain = decrypt(&wrapping?, context, wrapped)?;
        let key = Zeroizing::new(plain.as_slice().try_into().map_err(|_| INVALID)?);
        if commit(&key) != commitment {
            return Err(INVALID.into());
        }
        Ok(key)
    }
}

pub(super) fn commit(epoch: &Secret) -> Hash {
    use sha2::{Digest, Sha256};
    Hash(
        Sha256::new()
            .chain_update(b"vapor.epoch.commit.v1")
            .chain_update(&epoch[..])
            .finalize()
            .into(),
    )
}

// spec[impl crypto.device.hybrid-box]
pub(super) fn wrap(
    recipient: &BoxKey,
    context: &[u8],
    epoch: &Secret,
) -> Result<SealedBox, String> {
    let public = EncapsulationKey::try_from(recipient.as_bytes()).map_err(|_| INVALID)?;
    let (cipher, mut shared) = public.encapsulate();
    let wrapping = derive(shared.as_slice(), context);
    shared.as_mut_slice().zeroize();
    let mut bytes = cipher.to_vec();
    bytes.extend_from_slice(&encrypt(&wrapping?, context, &epoch[..])?);
    Ok(SealedBox(bytes))
}
