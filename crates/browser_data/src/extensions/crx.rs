//! CRX3: `Cr24`, the version, the header's length, a protobuf header of
//! signatures, then a zip archive. Follows Chromium's `crx_verifier.cc`.

use anyhow::{Context as _, Result, anyhow, bail};
use i18n::mark;
use ring::{digest, signature};

const MAX_HEADER_LENGTH: usize = 256 * 1024;
/// A store package carries a few proofs, and checking each one hashes the whole
/// archive.
const MAX_PROOFS: usize = 8;
const SIGNED_DATA_PREFIX: &[u8] = b"CRX3 SignedData\x00";
const RSA_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const ELLIPTIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const DAMAGED: &str = mark("The extension package is damaged.");

// Field numbers from `crx3.proto`.
const RSA_PROOF: u64 = 2;
const ELLIPTIC_PROOF: u64 = 3;
const SIGNED_HEADER_DATA: u64 = 10000;
const PROOF_PUBLIC_KEY: u64 = 1;
const PROOF_SIGNATURE: u64 = 2;
const SIGNED_DATA_ID: u64 = 1;

pub(super) struct Verified<'a> {
    pub public_key: &'a [u8],
    pub archive: &'a [u8],
}

pub(super) fn is_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|byte| matches!(byte, b'a'..=b'p'))
}

/// Chromium writes the first half of a key's SHA-256 with `a` to `p` for digits.
fn id_from_hash(hash: &[u8]) -> String {
    hash.iter()
        .take(16)
        .flat_map(|byte| [byte >> 4, byte & 15])
        .map(|digit| char::from(b'a' + digit))
        .collect()
}

pub(super) fn id_of(key: &[u8]) -> String {
    id_from_hash(digest::digest(&digest::SHA256, key).as_ref())
}

/// Checks that every signature holds and that one of them was made with the key
/// the id is derived from.
pub(super) fn verify<'a>(bytes: &'a [u8], id: &str) -> Result<Verified<'a>> {
    let rest = bytes
        .strip_prefix(b"Cr24")
        .context(mark("That file is not a Chrome extension package."))?;
    let (version, rest) = rest.split_first_chunk::<4>().context(DAMAGED)?;
    if u32::from_le_bytes(*version) != 3 {
        bail!(mark("Only CRX3 extension packages can be installed."));
    }
    let (length, rest) = rest.split_first_chunk::<4>().context(DAMAGED)?;
    let length = u32::from_le_bytes(*length) as usize;
    if length > MAX_HEADER_LENGTH || length >= rest.len() {
        bail!(DAMAGED);
    }
    let (header, archive) = rest.split_at_checked(length).context(DAMAGED)?;

    let mut proofs = Vec::new();
    let mut signed_header = None;
    for (number, value) in fields(header)? {
        match number {
            RSA_PROOF => proofs.push((value, RSA_KEY)),
            ELLIPTIC_PROOF => proofs.push((value, ELLIPTIC_KEY)),
            SIGNED_HEADER_DATA => signed_header = Some(value),
            _ => {}
        }
    }
    if proofs.len() > MAX_PROOFS {
        bail!(mark("The extension package has too many signatures."));
    }
    let signed_header = signed_header.context(DAMAGED)?;
    let declared = field(signed_header, SIGNED_DATA_ID)?;
    if declared.len() != 16 || id_from_hash(declared) != id {
        bail!(mark("The package belongs to a different extension."));
    }

    let message = [
        SIGNED_DATA_PREFIX,
        &u32::try_from(signed_header.len())?.to_le_bytes(),
        signed_header,
        archive,
    ]
    .concat();
    let mut own_key = None;
    for (proof, key_type) in proofs {
        let key = field(proof, PROOF_PUBLIC_KEY)?;
        let signed = field(proof, PROOF_SIGNATURE)?;
        let algorithm: &dyn signature::VerificationAlgorithm = if key_type == RSA_KEY {
            // Extensions that started as CRX2 kept their 1024-bit keys.
            &signature::RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY
        } else {
            &signature::ECDSA_P256_SHA256_ASN1
        };
        let public_key = subject_public_key(key, key_type)
            .context(mark("The package has an unreadable key."))?;
        signature::UnparsedPublicKey::new(algorithm, public_key)
            .verify(&message, signed)
            .map_err(|_| anyhow!(mark("The package's signature does not match its contents.")))?;
        if id_of(key) == id {
            own_key = Some(key);
        }
    }
    Ok(Verified {
        public_key: own_key.context(mark(
            "The package is not signed by the extension's own key.",
        ))?,
        archive,
    })
}

fn varint(bytes: &mut &[u8]) -> Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (byte, rest) = bytes.split_first().context(DAMAGED)?;
        *bytes = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    bail!(DAMAGED)
}

/// The length-delimited fields of one protobuf message.
fn fields(mut bytes: &[u8]) -> Result<Vec<(u64, &[u8])>> {
    let mut fields = Vec::new();
    while !bytes.is_empty() {
        let tag = varint(&mut bytes)?;
        let skip = match tag & 7 {
            0 => {
                varint(&mut bytes)?;
                continue;
            }
            1 => 8,
            5 => 4,
            2 => usize::try_from(varint(&mut bytes)?)?,
            _ => bail!(DAMAGED),
        };
        let (value, rest) = bytes.split_at_checked(skip).context(DAMAGED)?;
        bytes = rest;
        if tag & 7 == 2 {
            fields.push((tag >> 3, value));
        }
    }
    Ok(fields)
}

fn field(message: &[u8], wanted: u64) -> Result<&[u8]> {
    fields(message)?
        .into_iter()
        .find_map(|(number, value)| (number == wanted).then_some(value))
        .context(DAMAGED)
}

/// Splits one DER element into its tag, its content and what follows it.
fn element(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    let (&first, mut rest) = rest.split_first()?;
    let mut length = usize::from(first);
    if first & 0x80 != 0 {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 3 {
            return None;
        }
        let (digits, after) = rest.split_at_checked(count)?;
        length = digits
            .iter()
            .fold(0, |length, &digit| (length << 8) | usize::from(digit));
        rest = after;
    }
    let (content, rest) = rest.split_at_checked(length)?;
    Some((tag, content, rest))
}

/// The key inside a `SubjectPublicKeyInfo`, which is the form `ring` takes.
fn subject_public_key<'a>(info: &'a [u8], key_type: &[u8]) -> Option<&'a [u8]> {
    let (0x30, info, []) = element(info)? else {
        return None;
    };
    let (0x30, algorithm, rest) = element(info)? else {
        return None;
    };
    let (0x06, identifier, _) = element(algorithm)? else {
        return None;
    };
    let (0x03, bits, []) = element(rest)? else {
        return None;
    };
    let (&unused_bits, key) = bits.split_first()?;
    (identifier == key_type && unused_bits == 0).then_some(key)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use async_zip::{Compression, ZipEntryBuilder, base::write::ZipFileWriter};
    use ring::{
        digest,
        rand::{SecureRandom as _, SystemRandom},
        signature::{self, KeyPair as _},
    };
    use rsa::{Pkcs1v15Sign, RsaPrivateKey, pkcs8::EncodePublicKey as _, rand_core};

    const EC_PREFIX: [u8; 26] = [
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
        0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ];
    const SHA256_DIGEST_INFO: [u8; 19] = [
        0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
        0x05, 0x00, 0x04, 0x20,
    ];

    struct SystemRng(SystemRandom);

    impl rand_core::CryptoRng for SystemRng {}

    impl rand_core::RngCore for SystemRng {
        fn next_u32(&mut self) -> u32 {
            let mut bytes = [0; 4];
            self.fill_bytes(&mut bytes);
            u32::from_le_bytes(bytes)
        }

        fn next_u64(&mut self) -> u64 {
            let mut bytes = [0; 8];
            self.fill_bytes(&mut bytes);
            u64::from_le_bytes(bytes)
        }

        fn fill_bytes(&mut self, destination: &mut [u8]) {
            if self.0.fill(destination).is_err() {
                destination.fill(0);
            }
        }

        fn try_fill_bytes(&mut self, destination: &mut [u8]) -> Result<(), rand_core::Error> {
            self.fill_bytes(destination);
            Ok(())
        }
    }

    enum PrivateKey {
        Ecdsa(signature::EcdsaKeyPair),
        Rsa(Box<RsaPrivateKey>),
    }

    pub(in crate::extensions) struct Signer {
        private_key: PrivateKey,
        pub public_key: Vec<u8>,
    }

    impl Signer {
        pub(in crate::extensions) fn ecdsa() -> Result<Self> {
            let random = SystemRandom::new();
            let algorithm = &signature::ECDSA_P256_SHA256_ASN1_SIGNING;
            let document = signature::EcdsaKeyPair::generate_pkcs8(algorithm, &random)
                .map_err(|_| anyhow::anyhow!("no key"))?;
            let pair = signature::EcdsaKeyPair::from_pkcs8(algorithm, document.as_ref(), &random)
                .map_err(|_| anyhow::anyhow!("bad key"))?;
            let public_key = [&EC_PREFIX[..], pair.public_key().as_ref()].concat();
            Ok(Self {
                private_key: PrivateKey::Ecdsa(pair),
                public_key,
            })
        }

        // 1024 bits, as extensions that came from CRX2 still have.
        pub(in crate::extensions) fn rsa() -> Result<Self> {
            let private_key = RsaPrivateKey::new(&mut SystemRng(SystemRandom::new()), 1024)?;
            let public_key = private_key
                .to_public_key()
                .to_public_key_der()?
                .as_bytes()
                .to_vec();
            Ok(Self {
                private_key: PrivateKey::Rsa(Box::new(private_key)),
                public_key,
            })
        }

        pub(in crate::extensions) fn id(&self) -> String {
            id_from_hash(digest::digest(&digest::SHA256, &self.public_key).as_ref())
        }

        fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
            Ok(match &self.private_key {
                PrivateKey::Ecdsa(pair) => pair
                    .sign(&SystemRandom::new(), message)
                    .map_err(|_| anyhow::anyhow!("signing failed"))?
                    .as_ref()
                    .to_vec(),
                PrivateKey::Rsa(key) => {
                    let hash = digest::digest(&digest::SHA256, message);
                    key.sign(
                        Pkcs1v15Sign::new_unprefixed(),
                        &[&SHA256_DIGEST_INFO[..], hash.as_ref()].concat(),
                    )?
                }
            })
        }

        fn proof_field(&self) -> u64 {
            match self.private_key {
                PrivateKey::Rsa(_) => 2,
                PrivateKey::Ecdsa(_) => 3,
            }
        }
    }

    fn id_from_hash(hash: &[u8]) -> String {
        hash.iter()
            .take(16)
            .flat_map(|byte| [byte >> 4, byte & 15])
            .map(|nibble| char::from(b'a' + nibble))
            .collect()
    }

    fn raw_id(id: &str) -> Vec<u8> {
        id.as_bytes()
            .chunks(2)
            .map(|pair| {
                pair.iter()
                    .fold(0, |byte, letter| (byte << 4) | (letter - b'a'))
            })
            .collect()
    }

    fn varint(mut value: u64, out: &mut Vec<u8>) {
        while value >= 0x80 {
            out.push((value & 0x7f) as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    fn field(number: u64, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        varint(number << 3 | 2, &mut out);
        varint(bytes.len() as u64, &mut out);
        out.extend_from_slice(bytes);
        out
    }

    fn assemble(header: &[u8], archive: &[u8]) -> Result<Vec<u8>> {
        Ok([
            &b"Cr24"[..],
            &3u32.to_le_bytes(),
            &u32::try_from(header.len())?.to_le_bytes(),
            header,
            archive,
        ]
        .concat())
    }

    pub(in crate::extensions) fn build_crx(
        archive: &[u8],
        id: &str,
        signers: &[&Signer],
    ) -> Result<Vec<u8>> {
        let signed_header = field(1, &raw_id(id));
        let message = [
            &b"CRX3 SignedData\x00"[..],
            &u32::try_from(signed_header.len())?.to_le_bytes(),
            &signed_header,
            archive,
        ]
        .concat();
        let mut header = Vec::new();
        for signer in signers {
            let proof = [
                field(1, &signer.public_key),
                field(2, &signer.sign(&message)?),
            ]
            .concat();
            header.extend(field(signer.proof_field(), &proof));
        }
        header.extend(field(10000, &signed_header));
        assemble(&header, archive)
    }

    pub(in crate::extensions) fn zip_of(entries: &[(&str, &[u8])]) -> Result<Vec<u8>> {
        futures::executor::block_on(async {
            let mut writer = ZipFileWriter::new(Vec::new());
            for (name, data) in entries {
                let entry = ZipEntryBuilder::new((*name).into(), Compression::Deflate);
                writer.write_entry_whole(entry, data).await?;
            }
            Ok(writer.close().await?)
        })
    }

    #[test]
    fn a_package_signed_by_its_own_key_is_accepted() -> Result<()> {
        for signer in [Signer::ecdsa()?, Signer::rsa()?] {
            assert_eq!(id_of(&signer.public_key), signer.id());
            let crx = build_crx(b"archive-bytes", &signer.id(), &[&signer])?;
            let verified = verify(&crx, &signer.id())?;
            assert_eq!(verified.archive, b"archive-bytes");
            assert_eq!(verified.public_key, signer.public_key);
        }
        let own = Signer::ecdsa()?;
        let publisher = Signer::rsa()?;
        let crx = build_crx(b"archive-bytes", &own.id(), &[&publisher, &own])?;
        assert_eq!(verify(&crx, &own.id())?.public_key, own.public_key);
        Ok(())
    }

    fn refused(crx: &[u8], id: &str) -> Option<String> {
        verify(crx, id).err().map(|error| error.to_string())
    }

    fn assert_refused(crx: &[u8], id: &str, expected: &str, what: &str) {
        let error = refused(crx, id).unwrap_or_default();
        assert!(error.contains(expected), "{what}: {error:?}");
    }

    #[test]
    fn anything_that_does_not_prove_the_id_is_refused() -> Result<()> {
        let own = Signer::ecdsa()?;
        let rsa = Signer::rsa()?;
        let other = Signer::ecdsa()?;
        let id = own.id();
        let good = build_crx(b"archive-bytes", &id, &[&own])?;

        const OTHER_EXTENSION: &str = "belongs to a different extension";
        const SIGNATURE_MISMATCH: &str = "signature does not match";
        const NOT_OWN_KEY: &str = "not signed by the extension's own key";
        const NOT_A_PACKAGE: &str = "not a Chrome extension package";

        assert_refused(&good, &other.id(), OTHER_EXTENSION, "another id");

        let mut tampered = good.clone();
        if let Some(byte) = tampered.last_mut() {
            *byte ^= 1;
        }
        assert_refused(&tampered, &id, SIGNATURE_MISMATCH, "changed archive");

        for signer in [&own, &rsa] {
            let id = signer.id();
            let mut crx = build_crx(b"archive-bytes", &id, &[signer])?;
            // The signature ends right before the signed header (field 10000).
            let position = crx.len() - b"archive-bytes".len() - 22 - 1;
            if let Some(byte) = crx.get_mut(position) {
                *byte ^= 1;
            }
            assert_refused(&crx, &id, SIGNATURE_MISMATCH, "changed signature");
        }

        let borrowed = build_crx(b"archive-bytes", &id, &[&other])?;
        assert_refused(&borrowed, &id, NOT_OWN_KEY, "signed by another key only");

        let unsigned = build_crx(b"archive-bytes", &id, &[])?;
        assert_refused(&unsigned, &id, NOT_OWN_KEY, "not signed");

        let mut version_two = good.clone();
        if let Some(byte) = version_two.get_mut(4) {
            *byte = 2;
        }
        let mut huge_header = good.clone();
        if let Some(byte) = huge_header.get_mut(11) {
            *byte = 0x7f;
        }
        let garbage_header = assemble(&[0xff; 12], b"archive-bytes")?;
        let no_signed_id = assemble(&[], b"archive-bytes")?;
        let zip = zip_of(&[("manifest.json", b"{}")])?;
        let truncated = good.get(..20).unwrap_or_default().to_vec();
        for (crx, expected, what) in [
            (&version_two, "Only CRX3", "version two"),
            (&huge_header, DAMAGED, "huge header"),
            (&garbage_header, DAMAGED, "garbage header"),
            (&no_signed_id, DAMAGED, "no signed id"),
            (&zip, NOT_A_PACKAGE, "a bare zip"),
            (&truncated, DAMAGED, "truncated"),
            (&Vec::new(), NOT_A_PACKAGE, "empty"),
        ] {
            assert_refused(crx, &id, expected, what);
        }
        Ok(())
    }

    #[test]
    fn more_proofs_than_the_store_writes_are_refused_before_any_is_checked() -> Result<()> {
        const TOO_MANY: &str = "too many signatures";
        let own = Signer::ecdsa()?;
        let id = own.id();
        let eight = build_crx(b"archive-bytes", &id, &[&own; 8])?;
        assert_eq!(verify(&eight, &id)?.public_key, own.public_key);
        let nine = build_crx(b"archive-bytes", &id, &[&own; 9])?;
        assert_refused(&nine, &id, TOO_MANY, "nine proofs");

        // None of these verifies, so checking even one would say so instead.
        let forged = [field(1, &own.public_key), field(2, b"not a signature")].concat();
        let mut header = field(10000, &field(1, &raw_id(&id)));
        for _ in 0..1000 {
            header.extend(field(3, &forged));
        }
        let crx = assemble(&header, b"archive")?;
        assert_refused(&crx, &id, TOO_MANY, "a thousand proofs");
        Ok(())
    }

    #[test]
    fn a_second_proof_that_does_not_verify_spoils_the_package() -> Result<()> {
        let own = Signer::ecdsa()?;
        let forger = Signer::ecdsa()?;
        let id = own.id();
        let signed_header = field(1, &raw_id(&id));
        let message = [
            &b"CRX3 SignedData\x00"[..],
            &u32::try_from(signed_header.len())?.to_le_bytes(),
            &signed_header,
            b"archive",
        ]
        .concat();
        let good = [field(1, &own.public_key), field(2, &own.sign(&message)?)].concat();
        let bad = [
            field(1, &forger.public_key),
            field(2, &forger.sign(b"something else")?),
        ]
        .concat();
        let header = [
            field(3, &good),
            field(3, &bad),
            field(10000, &signed_header),
        ]
        .concat();
        let crx = assemble(&header, b"archive")?;
        assert_refused(
            &crx,
            &id,
            "signature does not match",
            "a forged second proof",
        );
        // An elliptic key offered as an RSA proof.
        let header = [field(2, &good), field(10000, &signed_header)].concat();
        let crx = assemble(&header, b"archive")?;
        assert_refused(&crx, &id, "unreadable key", "the wrong kind of key");
        Ok(())
    }
}
