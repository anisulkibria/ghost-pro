//! Backups that only the owner can open.
//!
//! A copy of a site kept with another company is a copy of its members, its
//! orders and its unpublished work. It is encrypted before it leaves this
//! machine, with a password the owner chose and that is not stored with it.
//!
//! The file is a header and then frames of up to a megabyte, each sealed with
//! AES-256-GCM under a key made from the password and the file's own salt.
//! Frames are numbered and the last one is marked, so one that is missing,
//! repeated, reordered or cut off the end is noticed. Nothing is ever held in
//! memory whole, or written to disk in between.
use pro_core::{ProError, Result};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use std::io::{self, Read, Write};

const MAGIC: &[u8; 8] = b"VUUUTBK1";
const FRAME: usize = 1024 * 1024;
const TAG: usize = 16;
/// OWASP's figure for PBKDF2-HMAC-SHA256.
const ROUNDS: u32 = 600_000;

fn key(password: &str, salt: &[u8; 16]) -> LessSafeKey {
    let mut bytes = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(ROUNDS).expect("not zero"),
        salt,
        password.as_bytes(),
        &mut bytes,
    );
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &bytes).expect("32 bytes"))
}

/// Each file has a key of its own, so a frame's number is nonce enough.
fn nonce(number: u64, last: bool) -> Nonce {
    let mut n = [0u8; 12];
    n[0] = last as u8;
    n[4..].copy_from_slice(&number.to_be_bytes());
    Nonce::assume_unique_for_key(n)
}

/// Read up to a whole frame; short only at the end.
fn fill(from: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<()> {
    buf.clear();
    from.take(FRAME as u64).read_to_end(buf).map(|_| ())
}

/// Reads as the encrypted form of what it reads from.
pub struct Sealer<R: Read> {
    from: R,
    key: LessSafeKey,
    number: u64,
    /// The frame after the one going out: only by looking ahead is it known
    /// which is the last.
    ahead: Vec<u8>,
    out: Vec<u8>,
    at: usize,
    done: bool,
}

impl<R: Read> Sealer<R> {
    pub fn new(mut from: R, password: &str) -> Result<Self> {
        let mut salt = [0u8; 16];
        SystemRandom::new().fill(&mut salt).map_err(|_| ProError::internal("no randomness for a salt"))?;
        let mut ahead = Vec::new();
        fill(&mut from, &mut ahead)?;
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&salt);
        Ok(Self { from, key: key(password, &salt), number: 0, ahead, out, at: 0, done: false })
    }

    fn next_frame(&mut self) -> io::Result<()> {
        let mut frame = std::mem::take(&mut self.ahead);
        fill(&mut self.from, &mut self.ahead)?;
        let last = self.ahead.is_empty();
        self.key
            .seal_in_place_append_tag(nonce(self.number, last), Aad::from(MAGIC), &mut frame)
            .map_err(|_| io::Error::other("could not encrypt"))?;
        self.number += 1;
        self.done = last;
        self.out.clear();
        self.out.extend_from_slice(&(frame.len() as u32).to_be_bytes());
        self.out.extend_from_slice(&frame);
        self.at = 0;
        Ok(())
    }
}

impl<R: Read> Read for Sealer<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at == self.out.len() {
            if self.done {
                return Ok(0);
            }
            self.next_frame()?;
        }
        let n = buf.len().min(self.out.len() - self.at);
        buf[..n].copy_from_slice(&self.out[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Write the plain form of an encrypted file.
pub fn unseal(from: &mut impl Read, to: &mut impl Write, password: &str) -> Result<u64> {
    let broken = |what: &str| ProError::BadRequest(format!("This backup cannot be opened: {what}."));
    let mut head = [0u8; 24];
    from.read_exact(&mut head).map_err(|_| broken("it is not a Vuuut backup"))?;
    if &head[..8] != MAGIC {
        return Err(broken("it is not a Vuuut backup"));
    }
    let salt: [u8; 16] = head[8..].try_into().expect("16 bytes");
    let key = key(password, &salt);
    let mut total = 0u64;
    let mut number = 0u64;
    loop {
        let mut size = [0u8; 4];
        from.read_exact(&mut size).map_err(|_| broken("the end of the file is missing"))?;
        let size = u32::from_be_bytes(size) as usize;
        if !(TAG..=FRAME + TAG).contains(&size) {
            return Err(broken("it is damaged"));
        }
        let mut frame = vec![0u8; size];
        from.read_exact(&mut frame).map_err(|_| broken("the end of the file is missing"))?;
        let mut copy = frame.clone();
        let (plain, last) = match key.open_in_place(nonce(number, false), Aad::from(MAGIC), &mut frame) {
            Ok(plain) => (plain, false),
            Err(_) => match key.open_in_place(nonce(number, true), Aad::from(MAGIC), &mut copy) {
                Ok(plain) => (plain, true),
                Err(_) if number == 0 => return Err(broken("the password is not the one it was made with")),
                Err(_) => return Err(broken("it is damaged")),
            },
        };
        to.write_all(plain)?;
        total += plain.len() as u64;
        if last {
            return Ok(total);
        }
        number += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sealed(plain: &[u8], password: &str) -> Vec<u8> {
        let mut out = Vec::new();
        Sealer::new(plain, password).unwrap().read_to_end(&mut out).unwrap();
        out
    }

    fn opened(sealed: &[u8], password: &str) -> std::result::Result<Vec<u8>, String> {
        let mut out = Vec::new();
        unseal(&mut &sealed[..], &mut out, password).map(|_| out).map_err(|e| e.to_string())
    }

    #[test]
    fn what_goes_in_comes_out() {
        for size in [0, 1, FRAME - 1, FRAME, FRAME + 1, 2 * FRAME + 77] {
            let plain: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let there = sealed(&plain, "correct horse");
            assert_eq!(opened(&there, "correct horse").unwrap(), plain, "{size} bytes");
        }
        assert_ne!(sealed(b"same", "p"), sealed(b"same", "p"), "each file has its own salt");
    }

    #[test]
    fn damage_and_wrong_passwords_are_noticed() {
        let plain = vec![7u8; 2 * FRAME + 10];
        let good = sealed(&plain, "correct horse");
        assert!(opened(&good, "wrong").unwrap_err().contains("password"));
        assert!(opened(b"PK\x03\x04 a zip file, not one of ours", "x").unwrap_err().contains("not a Vuuut backup"));

        // Cut exactly between frames, where nothing looks wrong but the end.
        let frame = 4 + FRAME + TAG;
        assert!(opened(&good[..24 + 2 * frame], "correct horse").unwrap_err().contains("end of the file"));
        // Two frames swapped.
        let mut swapped = good.clone();
        let (a, b) = (24, 24 + frame);
        for i in 0..frame {
            swapped.swap(a + i, b + i);
        }
        assert!(opened(&swapped, "correct horse").is_err());
        let mut flipped = good;
        flipped[24 + frame + 100] ^= 1;
        assert!(opened(&flipped, "correct horse").unwrap_err().contains("damaged"));
    }
}
