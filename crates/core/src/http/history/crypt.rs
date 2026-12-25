//! Seals what `history.db` holds: XChaCha20-Poly1305 with a random 192-bit nonce per record,
//! each one bound to the entry it belongs to.

use chacha20poly1305::aead::{Aead, Generate, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use secrecy::{ExposeSecret, SecretString};
use zeroize::{Zeroize, Zeroizing};

const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 24;
const CHECK: &[u8] = b"carapace history";

/// What a sealed record is and whose it is; a record moved to another entry, or to another
/// column, does not open.
#[derive(Clone, Copy)]
pub enum Place<'a> {
    Check { store_id: &'a str },
    Summary(&'a EntryRef<'a>),
    Detail(&'a EntryRef<'a>),
}

pub struct EntryRef<'a> {
    pub id: &'a str,
    pub request_id: &'a str,
    pub at: i64,
}

impl Place<'_> {
    fn bytes(self) -> Vec<u8> {
        let entry = |kind: &str, e: &EntryRef| {
            format!(
                "carapace-history/1\n{kind}\n{}\n{}\n{}",
                e.id, e.request_id, e.at
            )
        };
        match self {
            Place::Check { store_id } => format!("carapace-history/1\ncheck\n{store_id}"),
            Place::Summary(e) => entry("summary", e),
            Place::Detail(e) => entry("detail", e),
        }
        .into_bytes()
    }
}

/// Wipes its key when dropped.
pub struct Cipher(XChaCha20Poly1305);

impl Cipher {
    /// A new random key and its form for the keychain. `None` when the system has no
    /// randomness to give.
    pub fn generate() -> Option<(Self, SecretString)> {
        let mut key = Key::try_generate().ok()?;
        let cipher = Self(XChaCha20Poly1305::new(&key));
        let text = SecretString::from(data_encoding::BASE64.encode(&key));
        key.zeroize();
        Some((cipher, text))
    }

    pub fn from_keychain(text: &SecretString) -> Option<Self> {
        let raw = Zeroizing::new(
            data_encoding::BASE64
                .decode(text.expose_secret().as_bytes())
                .ok()?,
        );
        if raw.len() != KEY_BYTES {
            return None;
        }
        XChaCha20Poly1305::new_from_slice(&raw).ok().map(Self)
    }

    /// The nonce, then the ciphertext and its tag.
    pub fn seal(&self, place: Place<'_>, plain: &[u8]) -> Option<Vec<u8>> {
        let nonce = XNonce::try_generate().ok()?;
        let aad = place.bytes();
        let payload = Payload {
            msg: plain,
            aad: &aad,
        };
        let sealed = self.0.encrypt(&nonce, payload).ok()?;
        let mut out = Vec::with_capacity(NONCE_BYTES + sealed.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        Some(out)
    }

    pub fn open(&self, place: Place<'_>, sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let (nonce, body) = sealed.split_at_checked(NONCE_BYTES)?;
        let nonce = XNonce::try_from(nonce).ok()?;
        let aad = place.bytes();
        let payload = Payload {
            msg: body,
            aad: &aad,
        };
        self.0.decrypt(&nonce, payload).ok().map(Zeroizing::new)
    }

    pub fn seal_check(&self, store_id: &str) -> Option<Vec<u8>> {
        self.seal(Place::Check { store_id }, CHECK)
    }

    pub fn opens_check(&self, store_id: &str, sealed: &[u8]) -> bool {
        self.open(Place::Check { store_id }, sealed)
            .is_some_and(|plain| *plain == CHECK)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: EntryRef = EntryRef {
        id: "a",
        request_id: "r",
        at: 7,
    };

    #[test]
    fn a_record_opens_only_where_it_was_sealed() {
        let (cipher, text) = Cipher::generate().unwrap();
        let sealed = cipher.seal(Place::Summary(&ENTRY), b"plain text").unwrap();
        assert!(!sealed.windows(5).any(|w| w == b"plain"));
        let again = Cipher::from_keychain(&text).unwrap();
        let open = |place| again.open(place, &sealed).map(|p| p.to_vec());
        assert_eq!(open(Place::Summary(&ENTRY)).unwrap(), b"plain text");
        assert!(open(Place::Detail(&ENTRY)).is_none());
        for other in [
            EntryRef { id: "b", ..ENTRY },
            EntryRef {
                request_id: "s",
                ..ENTRY
            },
            EntryRef { at: 8, ..ENTRY },
        ] {
            assert!(again.open(Place::Summary(&other), &sealed).is_none());
        }
    }

    #[test]
    fn a_changed_cut_or_foreign_record_does_not_open() {
        let (cipher, _) = Cipher::generate().unwrap();
        let place = Place::Detail(&ENTRY);
        let sealed = cipher.seal(place, b"x").unwrap();
        for i in 0..sealed.len() {
            let mut changed = sealed.clone();
            changed[i] ^= 1;
            assert!(cipher.open(place, &changed).is_none(), "byte {i}");
            assert!(cipher.open(place, &sealed[..i]).is_none(), "cut at {i}");
        }
        let (other, _) = Cipher::generate().unwrap();
        assert!(other.open(place, &sealed).is_none());
    }

    #[test]
    fn every_record_has_its_own_nonce_and_every_store_its_own_key() {
        let (cipher, first) = Cipher::generate().unwrap();
        let seal = || cipher.seal(Place::Summary(&ENTRY), b"same").unwrap();
        assert_ne!(seal()[..NONCE_BYTES], seal()[..NONCE_BYTES]);
        let (_, second) = Cipher::generate().unwrap();
        assert_ne!(first.expose_secret(), second.expose_secret());
    }

    #[test]
    fn the_check_tells_the_key_and_the_store() {
        let (cipher, _) = Cipher::generate().unwrap();
        let sealed = cipher.seal_check("s1").unwrap();
        assert!(cipher.opens_check("s1", &sealed));
        assert!(!cipher.opens_check("s2", &sealed));
        let (other, _) = Cipher::generate().unwrap();
        assert!(!other.opens_check("s1", &sealed));
    }

    #[test]
    fn a_key_that_is_not_32_bytes_of_base64_is_refused() {
        for bad in ["", "abc", "!!!!", "AAAA"] {
            assert!(Cipher::from_keychain(&SecretString::from(bad)).is_none());
        }
    }
}
