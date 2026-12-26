//! The codes of an authenticator app (TOTP, RFC 6238), and recovery codes.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{self, UnparsedPublicKey, VerificationAlgorithm};

use crate::{ProError, Result};

const STEP_SECONDS: i64 = 30;
const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    SystemRandom::new().fill(&mut out).map_err(|_| ProError::internal("no randomness"))?;
    Ok(out)
}

/// A new secret, as the app wants it typed: base32.
pub fn new_secret() -> Result<String> {
    // 160 bits come out as exactly 32 letters.
    Ok(base32(&random::<20>()?))
}

fn base32(bytes: &[u8]) -> String {
    let (mut out, mut held, mut bits) = (String::new(), 0u32, 0);
    for b in bytes {
        held = (held << 8) | u32::from(*b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((held >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((held << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn unbase32(text: &str) -> Option<Vec<u8>> {
    let (mut out, mut held, mut bits) = (Vec::new(), 0u32, 0);
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        held = (held << 5) | ALPHABET.iter().position(|a| *a == c.to_ascii_uppercase())? as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((held >> bits) as u8);
            held &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The code for one half minute.
pub fn code_at(secret: &str, step: i64) -> Option<String> {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &unbase32(secret)?);
    let mac = hmac::sign(&key, &step.to_be_bytes());
    let mac = mac.as_ref();
    let at = usize::from(mac[19] & 15);
    let n = u32::from_be_bytes([mac[at] & 127, mac[at + 1], mac[at + 2], mac[at + 3]]);
    Some(format!("{:06}", n % 1_000_000))
}

pub fn step_of(unix: i64) -> i64 {
    unix.div_euclid(STEP_SECONDS)
}

/// The half minute a typed code belongs to, when it is right. A phone's clock
/// may be half a minute off. `after` is the last one used: a code works once.
pub fn check(secret: &str, typed: &str, now: i64, after: i64) -> Option<i64> {
    let typed: String = typed.chars().filter(char::is_ascii_digit).collect();
    if typed.len() != 6 {
        return None;
    }
    let step = step_of(now);
    // All three are looked at, whichever is right.
    [step - 1, step, step + 1].into_iter().filter(|s| *s > after).fold(None, |found, s| {
        let same = code_at(secret, s).is_some_and(|c| c.bytes().zip(typed.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0);
        if same { Some(s) } else { found }
    })
}

/// What the app reads out of the picture.
pub fn address(platform: &str, email: &str, secret: &str) -> String {
    let e = |s: &str| {
        s.bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b"-._~@".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
            .collect::<String>()
    };
    format!("otpauth://totp/{p}:{}?secret={secret}&issuer={p}&digits=6&period=30", e(email), p = e(platform))
}

/// Ten codes for when the phone is gone: `7h2kq-m4xzw`.
pub fn recovery_codes() -> Result<Vec<String>> {
    // Without the letters and digits people mistake for each other.
    const LETTERS: &[u8; 32] = b"abcdefghjkmnpqrstuvwxyz23456789w";
    (0..10)
        .map(|_| {
            let raw = random::<10>()?;
            let text: String = raw.iter().map(|b| LETTERS[usize::from(b & 31)] as char).collect();
            Ok(format!("{}-{}", &text[..5], &text[5..]))
        })
        .collect()
}

/// How a recovery code is kept, however it was typed.
pub fn recovery_hash(code: &str) -> String {
    crate::ids::sha256_hex(&code.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_lowercase())
}

// ---------------------------------------------------------------------------
// Passkeys (WebAuthn)
// ---------------------------------------------------------------------------

/// What a browser sends back about a passkey, everything base64url.
pub struct Answer<'a> {
    pub client_data: &'a str,
    pub authenticator_data: &'a str,
}

/// What has been checked in one.
pub struct Seen {
    pub challenge: String,
    pub counter: i64,
    client_data: Vec<u8>,
    authenticator_data: Vec<u8>,
}

pub fn unb64(text: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).map_err(|_| not_accepted("unreadable"))
}

fn not_accepted(why: &str) -> ProError {
    tracing::debug!("a passkey was not accepted: {why}");
    ProError::Unauthorized("That passkey was not accepted. Please try again.".into())
}

/// Check that an answer is about this platform, made just for it, and that the
/// device asked for a finger, a face or a PIN.
pub fn read(answer: &Answer<'_>, kind: &str, origin: &str, host: &str) -> Result<Seen> {
    let client_data = unb64(answer.client_data)?;
    let authenticator_data = unb64(answer.authenticator_data)?;
    let v: serde_json::Value = serde_json::from_slice(&client_data).map_err(|_| not_accepted("client data"))?;
    if v["type"] != kind {
        return Err(not_accepted("type"));
    }
    if v["origin"].as_str() != Some(origin) {
        return Err(not_accepted("origin"));
    }
    if authenticator_data.len() < 37 || authenticator_data[..32] != *ring::digest::digest(&ring::digest::SHA256, host.as_bytes()).as_ref() {
        return Err(not_accepted("address"));
    }
    // Present, and verified.
    if authenticator_data[32] & 0b101 != 0b101 {
        return Err(not_accepted("nobody confirmed it"));
    }
    let challenge = String::from_utf8(unb64(v["challenge"].as_str().unwrap_or(""))?).map_err(|_| not_accepted("challenge"))?;
    let counter = i64::from(u32::from_be_bytes(authenticator_data[33..37].try_into().unwrap_or_default()));
    Ok(Seen { challenge, counter, client_data, authenticator_data })
}

/// The kinds of keys that are accepted, as COSE numbers them: P-256, Ed25519
/// and RSA. Windows still makes RSA ones.
pub const ALGS: [i64; 3] = [-7, -8, -257];

/// The key itself, out of the wrapping every browser hands over.
fn bare_key(spki: &[u8], alg: i64) -> Option<Vec<u8>> {
    // SEQUENCE { SEQUENCE { algorithm }, BIT STRING { 0, key } }
    fn item(der: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let (tag, first) = (*der.first()?, *der.get(1)? as usize);
        let (len, at) = if first < 128 {
            (first, 2)
        } else {
            let n = first & 127;
            if !(1..=3).contains(&n) {
                return None;
            }
            (der.get(2..2 + n)?.iter().fold(0usize, |l, b| (l << 8) | usize::from(*b)), 2 + n)
        };
        Some((tag, der.get(at..at.checked_add(len)?)?, der.get(at + len..)?))
    }
    let (0x30, inside, rest) = item(spki)? else { return None };
    let (0x30, _, after) = item(inside)? else { return None };
    let (0x03, bits, end) = item(after)? else { return None };
    let key = bits.strip_prefix(&[0])?;
    let fits = match alg {
        -7 => key.len() == 65 && key[0] == 4,
        -8 => key.len() == 32,
        -257 => key.len() > 256,
        _ => false,
    };
    (rest.is_empty() && end.is_empty() && fits).then(|| key.to_vec())
}

/// Whether a public key can be kept and checked against later.
pub fn is_usable_key(spki: &[u8], alg: i64) -> bool {
    bare_key(spki, alg).is_some()
}

impl Seen {
    /// Whether it was signed by the key this is the public half of.
    pub fn signed_by(&self, spki: &[u8], alg: i64, signature: &[u8]) -> Result<()> {
        let key = bare_key(spki, alg).ok_or_else(|| not_accepted("key"))?;
        let how: &dyn VerificationAlgorithm = match alg {
            -7 => &signature::ECDSA_P256_SHA256_ASN1,
            -8 => &signature::ED25519,
            _ => &signature::RSA_PKCS1_2048_8192_SHA256,
        };
        let mut said = self.authenticator_data.clone();
        said.extend_from_slice(ring::digest::digest(&ring::digest::SHA256, &self.client_data).as_ref());
        UnparsedPublicKey::new(how, key).verify(&said, signature).map_err(|_| not_accepted("signature"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::KeyPair;

    /// The published examples, cut to six digits.
    #[test]
    fn codes_are_the_ones_every_app_shows() {
        let secret = base32(b"12345678901234567890");
        assert_eq!(secret, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        for (at, code) in [(59, "287082"), (1_111_111_109, "081804"), (1_234_567_890, "005924"), (20_000_000_000, "353130")] {
            assert_eq!(code_at(&secret, step_of(at)).as_deref(), Some(code));
        }
    }

    #[test]
    fn a_code_works_once_and_not_much_later() {
        let secret = new_secret().unwrap();
        assert_eq!((secret.len(), unbase32(&secret).unwrap().len()), (32, 20));
        let now = 1_800_000_000;
        let code = code_at(&secret, step_of(now)).unwrap();
        let used = check(&secret, &format!("{} {}", &code[..3], &code[3..]), now, 0).unwrap();
        assert_eq!(used, step_of(now));
        assert_eq!(check(&secret, &code, now, used), None, "not twice");
        assert!(check(&secret, &code, now + 30, 0).is_some(), "a slow clock");
        assert_eq!(check(&secret, &code, now + 90, 0), None);
        assert_eq!(check(&secret, "12345", now, 0), None);
    }

    #[test]
    fn recovery_codes_forgive_how_they_are_typed() {
        let codes = recovery_codes().unwrap();
        assert_eq!(codes.len(), 10);
        assert_eq!(recovery_hash(&codes[0]), recovery_hash(&codes[0].to_uppercase().replace('-', " ")));
        assert_ne!(recovery_hash(&codes[0]), recovery_hash(&codes[1]));
    }

    #[test]
    fn a_passkey_answers_for_one_site_and_one_question() {
        let (origin, host) = ("https://pro.example.com", "pro.example.com");
        let pair = signature::EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new()).unwrap();
        let pair = signature::EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_ASN1_SIGNING, pair.as_ref(), &SystemRandom::new()).unwrap();
        let mut spki = vec![0x30, 0x59, 0x30, 0x13, 6, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1, 6, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7, 3, 0x42, 0];
        spki.extend_from_slice(pair.public_key().as_ref());
        assert!(is_usable_key(&spki, -7) && !is_usable_key(&spki, -8) && !is_usable_key(&spki[..40], -7));

        let answer = |flags: u8, origin: &str| {
            let client = serde_json::json!({"type": "webauthn.get", "challenge": URL_SAFE_NO_PAD.encode("abc"), "origin": origin}).to_string();
            let mut data = ring::digest::digest(&ring::digest::SHA256, host.as_bytes()).as_ref().to_vec();
            data.push(flags);
            data.extend_from_slice(&7u32.to_be_bytes());
            (client, data)
        };
        let (client, data) = answer(5, origin);
        let (c, d) = (URL_SAFE_NO_PAD.encode(&client), URL_SAFE_NO_PAD.encode(&data));
        let seen = read(&Answer { client_data: &c, authenticator_data: &d }, "webauthn.get", origin, host).unwrap();
        assert_eq!((seen.challenge.as_str(), seen.counter), ("abc", 7));

        let mut said = data.clone();
        said.extend_from_slice(ring::digest::digest(&ring::digest::SHA256, client.as_bytes()).as_ref());
        let signed = pair.sign(&SystemRandom::new(), &said).unwrap();
        seen.signed_by(&spki, -7, signed.as_ref()).unwrap();
        assert!(seen.signed_by(&spki, -7, &signed.as_ref()[..20]).is_err());

        let bad = |flags: u8, from: &str, kind: &str, host: &str| {
            let (client, data) = answer(flags, from);
            read(&Answer { client_data: &URL_SAFE_NO_PAD.encode(client), authenticator_data: &URL_SAFE_NO_PAD.encode(data) }, kind, origin, host).is_err()
        };
        assert!(bad(5, "https://pro.example.com.evil.net", "webauthn.get", host));
        assert!(bad(1, origin, "webauthn.get", host), "nobody touched the sensor");
        assert!(bad(5, origin, "webauthn.create", host));
        assert!(bad(5, origin, "webauthn.get", "example.com"));
    }
}
