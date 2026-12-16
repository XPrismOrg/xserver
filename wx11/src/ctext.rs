// SPDX-License-Identifier: MIT
//
// Compound Text (the X Consortium's "Compound Text Encoding"), in which X
// input methods send what was typed: ISO 2022 switching between character
// sets, with UTF-8 and others as extensions.

use encoding_rs::{Encoding, BIG5, EUC_JP, EUC_KR, GB18030, GBK, KOI8_R, KOI8_U, UTF_8};

/// a character set for the bytes 0x20-0x7f (GL) or 0xa0-0xff (GR)
#[derive(Clone, Copy, PartialEq)]
enum Set {
    Ascii,
    /// JIS X 0201: almost ASCII, and half-width katakana
    Katakana,
    /// the upper half of an 8-bit encoding
    High(&'static Encoding),
    Latin1,
    /// two bytes each, as an EUC encoding has them
    Double(&'static Encoding),
    /// JIS X 0212: in EUC-JP after a 0x8f
    Jis0212,
    /// so many bytes each that we cannot read
    Unknown(usize),
}

fn set(multi: bool, high: bool, last: u8) -> Set {
    let by_label = |l: &str| Encoding::for_label(l.as_bytes()).map_or(Set::Unknown(1), Set::High);
    match (multi, high, last) {
        (true, _, b'A') => Set::Double(GBK),
        (true, _, b'B') => Set::Double(EUC_JP),
        (true, _, b'C') => Set::Double(EUC_KR),
        (true, _, b'D') => Set::Jis0212,
        (true, ..) => Set::Unknown(2),
        (_, false, b'B' | b'J') => Set::Ascii,
        (_, false, b'I') => Set::Katakana,
        (_, true, b'A') => Set::Latin1,
        (_, true, b'B') => by_label("iso-8859-2"),
        (_, true, b'C') => by_label("iso-8859-3"),
        (_, true, b'D') => by_label("iso-8859-4"),
        (_, true, b'F') => by_label("iso-8859-7"),
        (_, true, b'G') => by_label("iso-8859-6"),
        (_, true, b'H') => by_label("iso-8859-8"),
        (_, true, b'L') => by_label("iso-8859-5"),
        (_, true, b'M') => by_label("iso-8859-9"),
        (_, true, b'T') => by_label("tis-620"),
        (_, true, b'V') => by_label("iso-8859-10"),
        (_, true, b'Y') => by_label("iso-8859-13"),
        (_, true, b'_') => by_label("iso-8859-14"),
        (_, true, b'b') => by_label("iso-8859-15"),
        (_, true, b'f') => by_label("iso-8859-16"),
        _ => Set::Unknown(1),
    }
}

fn decode(encoding: &'static Encoding, bytes: &[u8], out: &mut String) {
    out.push_str(&encoding.decode_without_bom_handling(bytes).0);
}

impl Set {
    /// a run of bytes of this set
    fn read(self, bytes: &[u8], out: &mut String) {
        let high = || bytes.iter().map(|b| b | 0x80).collect::<Vec<u8>>();
        match self {
            Set::Ascii => out.extend(bytes.iter().map(|b| char::from(b & 0x7f))),
            Set::Latin1 => out.extend(bytes.iter().map(|b| char::from(b | 0x80))),
            Set::Katakana => {
                for b in high() {
                    decode(EUC_JP, &[0x8e, b], out);
                }
            }
            Set::High(e) | Set::Double(e) => decode(e, &high(), out),
            Set::Jis0212 => {
                for pair in high().chunks(2) {
                    let mut all = vec![0x8f];
                    all.extend(pair);
                    decode(EUC_JP, &all, out);
                }
            }
            Set::Unknown(n) => {
                out.extend(std::iter::repeat_n('\u{fffd}', bytes.len().div_ceil(n)));
            }
        }
    }
}

/// the encodings that extended segments name
fn named(name: &[u8]) -> Option<&'static Encoding> {
    let name = String::from_utf8_lossy(name).to_lowercase();
    match name.as_str() {
        "big5-0" | "big5hkscs-0" | "big5-e0" | "big5-e1" => Some(BIG5),
        "gbk-0" | "cp936" => Some(GBK),
        "gb18030.2000-0" | "gb18030.2000-1" | "gb18030-0" => Some(GB18030),
        "koi8-r" => Some(KOI8_R),
        "koi8-u" => Some(KOI8_U),
        "utf-8" | "utf8" => Some(UTF_8),
        n => Encoding::for_label(n.strip_prefix("microsoft-").unwrap_or(n).as_bytes()),
    }
}

/// the text that the bytes stand for; what is not valid becomes U+FFFD or
/// is left out
pub fn to_string(bytes: &[u8]) -> String {
    let mut out = String::new();
    let (mut left, mut right) = (Set::Ascii, Set::Latin1);
    let mut at = 0;
    while at < bytes.len() {
        let rest = &bytes[at..];
        match rest[0] {
            0x1b => {
                // ESC, intermediate bytes 0x20-0x2f, a final byte
                let n = rest[1..]
                    .iter()
                    .take_while(|b| (0x20..0x30).contains(*b))
                    .count();
                let Some(&last) = rest.get(1 + n) else {
                    break;
                };
                at += n + 2;
                match (&rest[1..1 + n], last) {
                    (b"%", b'G') => {
                        // UTF-8 until ESC % @
                        let text = &bytes[at..];
                        let end = text.windows(3).position(|w| w == b"\x1b%@");
                        let (text, skip) = end.map_or((text, text.len()), |e| (&text[..e], e + 3));
                        out.push_str(&String::from_utf8_lossy(text));
                        at += skip;
                    }
                    (b"%/", b'0'..=b'4') => {
                        // an extended segment: its length, its encoding's
                        // name, STX, the text
                        let Some(&[m, l]) = bytes.get(at..at + 2) else {
                            break;
                        };
                        let len = usize::from(m & 0x7f) * 128 + usize::from(l & 0x7f);
                        let end = (at + 2 + len).min(bytes.len());
                        let all = &bytes[at + 2..end];
                        at = end;
                        if let Some(stx) = all.iter().position(|b| *b == 2) {
                            match named(&all[..stx]) {
                                Some(e) => decode(e, &all[stx + 1..], &mut out),
                                None => out.push('\u{fffd}'),
                            }
                        }
                    }
                    (b"(", f) => left = set(false, false, f),
                    (b")", f) => right = set(false, false, f),
                    (b"-", f) => right = set(false, true, f),
                    (b"$" | b"$(", f) => left = set(true, false, f),
                    (b"$)", f) => right = set(true, false, f),
                    _ => {}
                }
            }
            // CSI: the direction of the text
            0x9b => {
                let n = rest.iter().position(|b| *b == b']');
                at += n.map_or(1, |n| n + 1);
            }
            b'\n' | b'\t' => {
                out.push(char::from(rest[0]));
                at += 1;
            }
            0..0x20 | 0x7f..0xa0 => at += 1,
            b => {
                let same = |c: &&u8| !matches!(**c, 0..0x20 | 0x7f..0xa0) && (**c ^ b) & 0x80 == 0;
                let n = rest.iter().take_while(same).count();
                let set = if b < 0x80 { left } else { right };
                set.read(&rest[..n], &mut out);
                at += n;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::to_string;

    #[test]
    fn character_sets() {
        for (bytes, text) in [
            (&b"plain"[..], "plain"),
            (b"caf\xe9", "café"),
            (b"\x1b-B\xb1\xb3", "ął"),
            (b"\x1b$(B\x46\x7c\x4b\x5c\x1b(B!", "日本!"),
            (b"\x1b$)B\xc6\xfc\xcb\xdc", "日本"),
            (b"\x1b$(A\x56\x50\x4e\x44", "中文"),
            (b"\x1b$)C\xc7\xd1\xb1\xdb", "한글"),
            (b"\x1b$(D\x30\x21", "丂"),
            (b"\x1b)I\xb1", "ｱ"),
            (b"a\x1b%G\xe2\x9c\x93\x1b%@b", "a✓b"),
            (b"\x1b%/2\x80\x8bbig5-0\x02\xa4\xa4\xa4\xe5x", "中文x"),
            (b"\x9b2]x", "x"),
            (b"\x1b-L\xbf", "П"),
        ] {
            assert_eq!(to_string(bytes), text, "{bytes:x?}");
        }
    }

    #[test]
    fn nonsense_is_harmless() {
        for bytes in [
            &b"\x1b"[..],
            b"\x1b$",
            b"\x1b%/2",
            b"\x1b%/2\xff",
            b"\x1b%/2\xff\xffx",
            b"\x1b%G\xff",
            b"\x1b$(B\x46",
            b"\x1b$(G\x21\x21",
            b"\x9b",
            b"\x1b$(D\x30",
            b"\0\x7f\x80",
        ] {
            to_string(bytes);
        }
        for a in 0..=255u8 {
            for b in 0..=255 {
                to_string(&[0x1b, a, b, 0x30, 0x80, 0xff]);
                to_string(&[0x1b, b'$', a, b, 0xb0]);
            }
        }
    }
}
