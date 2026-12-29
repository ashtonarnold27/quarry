//! Messages of version 3 of the PostgreSQL protocol: a letter, a length, and
//! fields one after the other.
//!
//! <https://www.postgresql.org/docs/current/protocol-message-formats.html>

use std::io::{self, Read};

/// Longer messages are refused, so that nobody can fill the memory with one.
const LONGEST: usize = 64 << 20;

pub fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn read_body(input: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if !(4..=LONGEST).contains(&length) {
        return Err(invalid("a message has an impossible length"));
    }
    let mut body = Vec::new();
    // Memory grows with what arrives, not with what was promised.
    input.take(length as u64 - 4).read_to_end(&mut body)?;
    if body.len() + 4 < length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(body)
}

/// The first message of a connection has no letter.
pub fn read_startup(input: &mut impl Read) -> io::Result<Vec<u8>> {
    read_body(input)
}

/// The next message, or none if the client hung up.
pub fn read_message(input: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut letter = [0];
    if input.read(&mut letter)? == 0 {
        return Ok(None);
    }
    Ok(Some((letter[0], read_body(input)?)))
}

/// Takes fields off the front of a message.
pub struct Fields<'a>(pub &'a [u8]);

impl<'a> Fields<'a> {
    pub fn bytes(&mut self, count: usize) -> io::Result<&'a [u8]> {
        let (taken, rest) =
            self.0.split_at_checked(count).ok_or_else(|| invalid("a message is too short"))?;
        self.0 = rest;
        Ok(taken)
    }

    pub fn byte(&mut self) -> io::Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    pub fn i16(&mut self) -> io::Result<i16> {
        Ok(i16::from_be_bytes(self.bytes(2)?.try_into().expect("two bytes")))
    }

    pub fn i32(&mut self) -> io::Result<i32> {
        Ok(i32::from_be_bytes(self.bytes(4)?.try_into().expect("four bytes")))
    }

    /// A text that ends with a zero.
    pub fn text(&mut self) -> io::Result<&'a str> {
        let end = self.0.iter().position(|b| *b == 0);
        let end = end.ok_or_else(|| invalid("a text has no end"))?;
        let text = std::str::from_utf8(self.bytes(end)?);
        self.bytes(1)?;
        text.map_err(|_| invalid("a text is not UTF-8"))
    }

    /// Something that may be missing, with its length in front.
    pub fn value(&mut self) -> io::Result<Option<&'a [u8]>> {
        match self.i32()? {
            -1 => Ok(None),
            length => {
                let length = usize::try_from(length).map_err(|_| invalid("a negative length"))?;
                self.bytes(length).map(Some)
            }
        }
    }

    /// A list, with its length in front.
    pub fn list<T>(
        &mut self,
        mut item: impl FnMut(&mut Self) -> io::Result<T>,
    ) -> io::Result<Vec<T>> {
        let count = self.i16()? as u16;
        (0..count).map(|_| item(self)).collect()
    }
}

/// Collects messages until they are sent together.
#[derive(Default)]
pub struct Out(pub Vec<u8>);

impl Out {
    pub fn message(&mut self, letter: u8, body: impl FnOnce(&mut Self)) {
        self.0.push(letter);
        self.sized(body, 0);
    }

    /// Writes something with its length in front, which counts `extra` bytes
    /// less than the length field and the body.
    fn sized(&mut self, body: impl FnOnce(&mut Self), extra: usize) {
        let start = self.0.len();
        self.i32(0);
        body(self);
        let length = (self.0.len() - start - extra) as i32;
        self.0[start..start + 4].copy_from_slice(&length.to_be_bytes());
    }

    pub fn value(&mut self, body: impl FnOnce(&mut Self)) {
        self.sized(body, 4);
    }

    pub fn i16(&mut self, value: i16) {
        self.0.extend(value.to_be_bytes());
    }

    pub fn i32(&mut self, value: i32) {
        self.0.extend(value.to_be_bytes());
    }

    pub fn text(&mut self, text: &str) {
        // A zero would end the text early.
        self.0.extend(text.bytes().filter(|b| *b != 0));
        self.0.push(0);
    }
}
