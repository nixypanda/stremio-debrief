#![allow(dead_code)]

use std::collections::BTreeMap;

use sha1::{Digest, Sha1};
use stremio_debrief::core::torrent::InfoHash;

enum BValue {
    Bytes(Vec<u8>),
    Int(i64),
    List(Vec<BValue>),
    Dict(BTreeMap<Vec<u8>, BValue>),
}

fn encode(value: &BValue, out: &mut Vec<u8>) {
    match value {
        BValue::Bytes(bytes) => {
            out.extend_from_slice(bytes.len().to_string().as_bytes());
            out.push(b':');
            out.extend_from_slice(bytes);
        }
        BValue::Int(number) => {
            out.push(b'i');
            out.extend_from_slice(number.to_string().as_bytes());
            out.push(b'e');
        }
        BValue::List(items) => {
            out.push(b'l');
            for item in items {
                encode(item, out);
            }
            out.push(b'e');
        }
        BValue::Dict(entries) => {
            out.push(b'd');
            for (key, item) in entries {
                encode(&BValue::Bytes(key.clone()), out);
                encode(item, out);
            }
            out.push(b'e');
        }
    }
}

fn text(value: impl Into<Vec<u8>>) -> BValue {
    BValue::Bytes(value.into())
}

fn dict(entries: Vec<(&str, BValue)>) -> BValue {
    BValue::Dict(
        entries
            .into_iter()
            .map(|(key, value)| (key.as_bytes().to_vec(), value))
            .collect(),
    )
}

pub fn content(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as u8
        })
        .collect()
}

fn hash_of(bytes: &[u8]) -> InfoHash {
    let digest = Sha1::digest(bytes);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex.parse().expect("sha1 is a valid info hash")
}

pub struct BuiltTorrent {
    pub bytes: Vec<u8>,
    pub hash: InfoHash,
    pub name: String,
    pub piece_len: u64,
    pub files: Vec<(String, Vec<u8>)>,
}

pub struct TorrentBuilder {
    name: String,
    piece_len: u64,
    files: Vec<(String, Vec<u8>)>,
    single: bool,
    announce: Option<String>,
    url_list: Option<String>,
    private: bool,
}

impl TorrentBuilder {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            piece_len: 16 * 1024,
            files: Vec::new(),
            single: false,
            announce: None,
            url_list: None,
            private: false,
        }
    }

    pub fn piece_len(mut self, len: u64) -> Self {
        self.piece_len = len;
        self
    }

    pub fn file(mut self, path: &str, content: impl Into<Vec<u8>>) -> Self {
        self.files.push((path.to_string(), content.into()));
        self
    }

    pub fn single(mut self, content: impl Into<Vec<u8>>) -> Self {
        self.single = true;
        self.files = vec![(self.name.clone(), content.into())];
        self
    }

    pub fn announce(mut self, tracker: &str) -> Self {
        self.announce = Some(tracker.to_string());
        self
    }

    pub fn url_list(mut self, url: &str) -> Self {
        self.url_list = Some(url.to_string());
        self
    }

    pub fn private(mut self) -> Self {
        self.private = true;
        self
    }

    pub fn build(self) -> BuiltTorrent {
        assert!(!self.files.is_empty(), "a torrent needs at least one file");
        assert!(self.piece_len > 0, "piece length must be positive");
        let relative = |path: &str| -> String {
            path.strip_prefix(&format!("{}/", self.name))
                .unwrap_or(path)
                .to_string()
        };
        let mut payload = Vec::new();
        for (_, bytes) in &self.files {
            payload.extend_from_slice(bytes);
        }
        let pieces: Vec<u8> = payload
            .chunks(self.piece_len as usize)
            .flat_map(|chunk| Sha1::digest(chunk).to_vec())
            .collect();
        let mut info: Vec<(&str, BValue)> = vec![
            ("name", text(self.name.clone())),
            ("piece length", BValue::Int(self.piece_len as i64)),
            ("pieces", BValue::Bytes(pieces)),
        ];
        if self.private {
            info.push(("private", BValue::Int(1)));
        }
        if self.single {
            info.push(("length", BValue::Int(self.files[0].1.len() as i64)));
        } else {
            info.push((
                "files",
                BValue::List(
                    self.files
                        .iter()
                        .map(|(path, bytes)| {
                            dict(vec![
                                ("length", BValue::Int(bytes.len() as i64)),
                                (
                                    "path",
                                    BValue::List(
                                        relative(path)
                                            .split('/')
                                            .map(|part| text(part.to_string()))
                                            .collect(),
                                    ),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ));
        }
        let info = dict(info);
        let mut encoded_info = Vec::new();
        encode(&info, &mut encoded_info);
        let hash = hash_of(&encoded_info);
        let mut root: Vec<(&str, BValue)> = vec![("info", info)];
        if let Some(announce) = &self.announce {
            root.push(("announce", text(announce.clone())));
        }
        if let Some(url_list) = &self.url_list {
            root.push(("url-list", text(url_list.clone())));
        }
        let root = dict(root);
        let mut bytes = Vec::new();
        encode(&root, &mut bytes);
        let files = if self.single {
            self.files
        } else {
            self.files
                .into_iter()
                .map(|(path, bytes)| {
                    (
                        format!(
                            "{}/{relative}",
                            self.name,
                            relative = {
                                let relative = path
                                    .strip_prefix(&format!("{}/", self.name))
                                    .unwrap_or(&path);
                                relative.to_string()
                            }
                        ),
                        bytes,
                    )
                })
                .collect()
        };
        BuiltTorrent {
            bytes,
            hash,
            name: self.name,
            piece_len: self.piece_len,
            files,
        }
    }
}
