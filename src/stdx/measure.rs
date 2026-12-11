use std::num::NonZeroU64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteSize(u64);

impl ByteSize {
    pub fn new(bytes: u64) -> Self {
        Self(bytes)
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteLen(NonZeroU64);

impl ByteLen {
    pub fn new(value: u64) -> Option<Self> {
        NonZeroU64::new(value).map(Self)
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteRange {
    start: u64,
    end: u64,
}

impl ByteRange {
    pub(crate) fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }

    pub fn start(&self) -> u64 {
        self.start
    }

    pub fn end(&self) -> u64 {
        self.end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeRequest {
    Whole(ByteRange),
    Partial(ByteRange),
}

const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

impl RangeRequest {
    pub fn parse(header: Option<&str>, len: ByteLen) -> Result<Self, Unsatisfiable> {
        let size = len.get();
        let Some(header) = header.filter(|header| !header.is_empty()) else {
            return Ok(Self::Whole(ByteRange {
                start: 0,
                end: size - 1,
            }));
        };
        let rest = header.strip_prefix("bytes=").ok_or(Unsatisfiable)?;
        let (first, second) = rest.split_once('-').ok_or(Unsatisfiable)?;
        if !first.bytes().all(|b| b.is_ascii_digit()) || !second.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(Unsatisfiable);
        }
        if first.is_empty() && second.is_empty() {
            return Err(Unsatisfiable);
        }
        let start = if first.is_empty() {
            let suffix = second.parse::<u64>().unwrap_or(u64::MAX);
            size.saturating_sub(suffix)
        } else {
            first.parse::<u64>().map_err(|_| Unsatisfiable)?
        };
        let end = if !first.is_empty() && !second.is_empty() {
            second
                .parse::<u64>()
                .map(|value| value.min(size - 1))
                .unwrap_or(size - 1)
        } else {
            size - 1
        };
        if start > MAX_SAFE_INTEGER || end > MAX_SAFE_INTEGER {
            return Err(Unsatisfiable);
        }
        if start >= size || end < start {
            return Err(Unsatisfiable);
        }
        Ok(Self::Partial(ByteRange { start, end }))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("range not satisfiable")]
pub struct Unsatisfiable;

#[cfg(test)]
mod tests {
    use super::*;

    fn byte_len(len: u64) -> ByteLen {
        ByteLen::new(len).unwrap()
    }

    fn range(start: u64, end: u64) -> ByteRange {
        ByteRange::new(start, end)
    }

    #[test]
    fn s_range_table() {
        #[rustfmt::skip]
        let cases: &[(Option<&str>, u64, Option<RangeRequest>)] = &[
            (None, 100, Some(RangeRequest::Whole(range(0, 99)))),
            (Some(""), 100, Some(RangeRequest::Whole(range(0, 99)))),
            (Some(" "), 100, None),
            (Some("bytes=0-0"), 100, Some(RangeRequest::Partial(range(0, 0)))),
            (Some("bytes=0-"), 100, Some(RangeRequest::Partial(range(0, 99)))),
            (Some("bytes=-5"), 100, Some(RangeRequest::Partial(range(95, 99)))),
            (Some("bytes=95-200"), 100, Some(RangeRequest::Partial(range(95, 99)))),
            (Some("bytes=100-"), 100, None),
            (Some("bytes=-0"), 100, None),
            (Some("bytes=-"), 100, None),
            (Some("bytes=-101"), 100, Some(RangeRequest::Partial(range(0, 99)))),
            (Some("bytes=10-1"), 100, None),
            (Some("bytes=0-1,2-3"), 100, None),
            (Some("invalid"), 100, None),
            (Some("Bytes=0-1"), 100, None),
            (Some("bytes=0 -1"), 100, None),
            (Some("bytes=0-1 "), 100, None),
            (Some("bytes=0-1\n"), 100, None),
            (Some("bytes=00-01"), 100, Some(RangeRequest::Partial(range(0, 1)))),
            (Some("bytes=000-000"), 100, Some(RangeRequest::Partial(range(0, 0)))),
            (Some("bytes=99-99"), 100, Some(RangeRequest::Partial(range(99, 99)))),
            (Some("bytes=99-"), 100, Some(RangeRequest::Partial(range(99, 99)))),
            (Some("bytes=0-18446744073709551615"), 100, Some(RangeRequest::Partial(range(0, 99)))),
            (Some("bytes=0-9007199254740992"), 100, Some(RangeRequest::Partial(range(0, 99)))),
            (Some("bytes=9007199254740992-"), 100, None),
            (Some("bytes=0-"), 9007199254740992, Some(RangeRequest::Partial(range(0, 9007199254740991)))),
            (Some("bytes=0-"), 18014398509481984, None),
            (Some("bytes=9007199254740992-"), 18014398509481984, None),
            (Some("bytes=9007199254740991-9007199254740991"), 18014398509481984, Some(RangeRequest::Partial(range(9007199254740991, 9007199254740991)))),
            (Some("bytes=0-9007199254740991"), 18014398509481984, Some(RangeRequest::Partial(range(0, 9007199254740991)))),
            (Some("bytes=0-9007199254740992"), 18014398509481984, None),
            (Some("bytes=-1"), 18014398509481984, None),
            (Some("bytes=-999999999999999999999999"), 100, Some(RangeRequest::Partial(range(0, 99)))),
            (Some("bytes=999999999999999999999999-"), 100, None),
            (Some("bytes=0-0"), 1, Some(RangeRequest::Partial(range(0, 0)))),
            (Some("bytes=-2"), 1, Some(RangeRequest::Partial(range(0, 0)))),
            (Some("bytes=1-"), 1, None),
            (Some("bytes=+0-1"), 100, None),
        ];
        for (index, (header, len, expected)) in cases.iter().enumerate() {
            assert_eq!(
                RangeRequest::parse(*header, byte_len(*len)).ok(),
                *expected,
                "row {}",
                index + 1
            );
        }
    }
}
