const MAX_DEPTH: u32 = 100;

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("invalid bencode")]
    Invalid,
}

pub(crate) enum BValue<'a> {
    Int(i128),
    Bytes(&'a [u8]),
    List(Vec<BNode<'a>>),
    Dict(Vec<(Vec<u8>, BNode<'a>)>),
}

pub(crate) struct BNode<'a> {
    value: BValue<'a>,
    start: usize,
    end: usize,
}

impl<'a> BNode<'a> {
    pub(crate) fn as_dict(&self) -> Option<&[(Vec<u8>, BNode<'a>)]> {
        match &self.value {
            BValue::Dict(entries) => Some(entries),
            _ => None,
        }
    }

    pub(crate) fn as_list(&self) -> Option<&[BNode<'a>]> {
        match &self.value {
            BValue::List(items) => Some(items),
            _ => None,
        }
    }

    pub(crate) fn as_bytes(&self) -> Option<&'a [u8]> {
        match &self.value {
            BValue::Bytes(bytes) => Some(*bytes),
            _ => None,
        }
    }

    pub(crate) fn as_int(&self) -> Option<i128> {
        match &self.value {
            BValue::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub(crate) fn span(&self) -> (usize, usize) {
        (self.start, self.end)
    }
}

pub(crate) struct Decoder<'a> {
    input: &'a [u8],
    pos: usize,
}

impl<'a> Decoder<'a> {
    pub(crate) fn new(input: &'a [u8]) -> Self {
        Self { input, pos: 0 }
    }

    fn byte(&self) -> Option<u8> {
        self.input.get(self.pos).copied()
    }

    pub(crate) fn parse(&mut self, depth: u32) -> Result<BNode<'a>, DecodeError> {
        if depth > MAX_DEPTH {
            return Err(DecodeError::Invalid);
        }
        let start = self.pos;
        match self.byte() {
            Some(b'i') => self.integer(start),
            Some(b'l') => self.list(start, depth),
            Some(b'd') => self.dict(start, depth),
            Some(b'0'..=b'9') => self.bytes(start),
            _ => Err(DecodeError::Invalid),
        }
    }

    fn integer(&mut self, start: usize) -> Result<BNode<'a>, DecodeError> {
        self.pos += 1;
        let rest = self.input.get(self.pos..).ok_or(DecodeError::Invalid)?;
        let end = rest
            .iter()
            .position(|byte| *byte == b'e')
            .ok_or(DecodeError::Invalid)?;
        let digits = rest.get(..end).ok_or(DecodeError::Invalid)?;
        let text = std::str::from_utf8(digits).map_err(|_| DecodeError::Invalid)?;
        let value = text.parse::<i128>().map_err(|_| DecodeError::Invalid)?;
        self.pos += end + 1;
        Ok(BNode {
            value: BValue::Int(value),
            start,
            end: self.pos,
        })
    }

    fn bytes(&mut self, start: usize) -> Result<BNode<'a>, DecodeError> {
        let mut len: usize = 0;
        loop {
            let byte = self.byte().ok_or(DecodeError::Invalid)?;
            self.pos += 1;
            match byte {
                b':' => break,
                b'0'..=b'9' => {
                    len = len
                        .checked_mul(10)
                        .and_then(|value| value.checked_add(usize::from(byte - b'0')))
                        .ok_or(DecodeError::Invalid)?;
                }
                _ => return Err(DecodeError::Invalid),
            }
        }
        let end = self.pos.checked_add(len).ok_or(DecodeError::Invalid)?;
        let value = self.input.get(self.pos..end).ok_or(DecodeError::Invalid)?;
        self.pos = end;
        Ok(BNode {
            value: BValue::Bytes(value),
            start,
            end,
        })
    }

    fn list(&mut self, start: usize, depth: u32) -> Result<BNode<'a>, DecodeError> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            if self.byte() == Some(b'e') {
                self.pos += 1;
                break;
            }
            items.push(self.parse(depth + 1)?);
        }
        Ok(BNode {
            value: BValue::List(items),
            start,
            end: self.pos,
        })
    }

    fn dict(&mut self, start: usize, depth: u32) -> Result<BNode<'a>, DecodeError> {
        self.pos += 1;
        let mut entries = Vec::new();
        loop {
            if self.byte() == Some(b'e') {
                self.pos += 1;
                break;
            }
            let key = self.parse(depth + 1)?;
            let BValue::Bytes(key) = key.value else {
                return Err(DecodeError::Invalid);
            };
            let value = self.parse(depth + 1)?;
            entries.push((key.to_vec(), value));
        }
        Ok(BNode {
            value: BValue::Dict(entries),
            start,
            end: self.pos,
        })
    }
}
