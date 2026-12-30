// SPDX-License-Identifier: GPL-3.0-or-later
//! VARA's compressed text: codes of up to ten bits for letters and phrases,
//! in eight books; each code also names the book the next one is in. Every
//! frame starts afresh, with its first book in three bits.

use std::sync::OnceLock;

/// The text of a code, and the book (from 0) of the next.
type Entry = (Vec<u8>, usize);

#[derive(Default)]
struct Node {
    next: [Option<Box<Node>>; 2],
    entry: Option<Entry>,
}

impl Node {
    fn put(&mut self, code: impl Iterator<Item = bool>, text: Vec<u8>, next: usize) {
        let at = code.fold(self, |at, b| {
            at.next[usize::from(b)].get_or_insert_default()
        });
        at.entry = Some((text, next));
    }
}

/// The book whose codes are the bytes themselves.
const PLAIN: usize = 2;

fn books() -> &'static [Node; 8] {
    static BOOKS: OnceLock<[Node; 8]> = OnceLock::new();
    BOOKS.get_or_init(|| {
        let mut books: [Node; 8] = Default::default();
        for b in 0..=255u8 {
            books[PLAIN].put((0..8).rev().map(|i| b >> i & 1 != 0), vec![b], PLAIN);
        }
        for l in include_str!("phrases.txt")
            .lines()
            .filter(|l| !l.starts_with('#'))
        {
            let mut part = l.splitn(4, ' ');
            let mut part = || part.next().expect("four parts");
            let (book, code, next, text) = (part(), part(), part(), part());
            let number = |s: &str| s.parse::<usize>().expect("a book") - 1;
            let (book, next) = (&mut books[number(book)], number(next));
            let text = unescaped(&text[1..text.len() - 1]);
            if code == "*" {
                for b in text {
                    book.put((0..8).rev().map(|i| b >> i & 1 != 0), vec![b], next);
                }
            } else {
                book.put(code.bytes().map(|b| b == b'1'), text, next);
            }
        }
        books
    })
}

fn unescaped(s: &str) -> Vec<u8> {
    let mut out = vec![];
    let mut b = s.bytes();
    while let Some(c) = b.next() {
        out.push(match c {
            b'\\' => match b.next() {
                Some(b'r') => b'\r',
                Some(b'n') => b'\n',
                _ => b'\\',
            },
            c => c,
        });
    }
    out
}

/// The text of a compressed frame, if all of it can be read.
pub fn expand(payload: &[u8]) -> Option<Vec<u8>> {
    let bit = |i: usize| usize::from(payload[i / 8] >> (7 - i % 8) & 1);
    // a run of equal bits fills the last byte
    let mut end = payload.len() * 8;
    let last = bit(end.checked_sub(1)?);
    while end > 0 && bit(end - 1) == last {
        end -= 1;
    }
    if end < 3 {
        return None;
    }
    let mut book = (0..3).fold(0, |v, i| v << 1 | bit(i));
    let (mut at, mut out) = (3, vec![]);
    while at < end {
        let mut node = &books()[book];
        let (text, next) = loop {
            if let Some(e) = &node.entry {
                break e;
            }
            if at == end {
                return None;
            }
            node = node.next[bit(at)].as_deref()?;
            at += 1;
        };
        out.extend(text);
        book = *next;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The messages the list was learned from: they use all of it.
    #[test]
    fn lessons() {
        let hex = |s: &str| -> Vec<u8> {
            let byte = |i| u8::from_str_radix(&s[i..i + 2], 16).unwrap();
            (0..s.len()).step_by(2).map(byte).collect()
        };
        let mut n = 0;
        for l in include_str!("../tests/phrases.txt")
            .lines()
            .filter(|l| !l.starts_with('#'))
        {
            let (packed, plain) = l.split_once(' ').unwrap();
            assert!(expand(&hex(packed)) == Some(hex(plain)), "message {n}");
            n += 1;
        }
        assert_eq!(n, 11);
    }

    #[test]
    fn every_book_is_whole() {
        fn whole(n: &Node) -> usize {
            match (&n.entry, &n.next) {
                (Some(_), [None, None]) => 1,
                (None, [Some(a), Some(b)]) => whole(a) + whole(b),
                _ => panic!("a code is missing"),
            }
        }
        assert_eq!(books().iter().map(whole).sum::<usize>(), 515);
    }

    #[test]
    fn rubbish() {
        for b in [&b""[..], b"\0", b"\0\0\0", b"\xff", b"\xff\xff"] {
            assert_eq!(expand(b), None);
        }
        // cut short within a code
        assert_eq!(expand(&[0b0100_0101]), None);
    }
}
