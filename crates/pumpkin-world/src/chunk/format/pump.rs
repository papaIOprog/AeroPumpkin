use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::chunk::io::{RegionFile, sync_file, write_file_atomically};
use crate::chunk::{ChunkReadingError, ChunkWritingError};
use bytes::Bytes;
use pumpkin_util::math::vector2::Vector2;
use super::zstd;
use serde::{Deserialize, Serialize};

/// Upper bound on a single decompressed chunk payload (64 MiB) to guard against corrupt headers.
const MAX_DECOMPRESSED_CHUNK_BYTES: usize = 64 * 1024 * 1024;


pub struct PumpFile {
    path: PathBuf,
    pub data: PumpData,
    staged: bool,
    /// The file was written without a sync since the last sync.
    unsynced: bool,
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct PumpData {
    pub x: i32,
    pub z: i32,
    pub chunks: BTreeMap<String, Bytes>,
}

impl PumpFile {
    fn parse(r: Bytes) -> Result<PumpData, ChunkReadingError> {
        let mut cursor = std::io::Cursor::new(r);
        let mut reader = pumpkin_nbt::deserializer::NbtReadHelperJava::new(
            pumpkin_nbt::deserializer::NbtStreamReader(&mut cursor),
        );
        let nbt = pumpkin_nbt::Nbt::read_unnamed(&mut reader).map_err(|e| {
            ChunkReadingError::ParsingError(
                crate::chunk::ChunkParsingError::ErrorDeserializingChunk(e.to_string()),
            )
        })?;

        let x = nbt.get_int("x").unwrap_or(0);
        let z = nbt.get_int("z").unwrap_or(0);
        let mut chunks = BTreeMap::new();
        if let Some(chunks_tag) = nbt.get_compound("chunks") {
            for (k, v) in &chunks_tag.child_tags {
                if let pumpkin_nbt::tag::NbtTag::ByteArray(arr) = v {
                    let u8_vec: Vec<u8> = arr.iter().map(|&b| b as u8).collect();
                    chunks.insert(k.to_string(), u8_vec.into());
                }
            }
        }

        Ok(PumpData { x, z, chunks })
    }
}

impl RegionFile for PumpFile {
    type Config = ();
    type Encoded = Bytes;
    type Raw = Bytes;

    // Every flush rewrites the whole file, so saves are collected for a while first.
    const FLUSH_DELAY: Duration = Duration::from_secs(30);
    const CACHE_CAPACITY: usize = 32;

    fn file_name(region: Vector2<i32>) -> String {
        format!("r.{}.{}.pump", region.x, region.y)
    }

    fn open(path: &Path, region: Vector2<i32>) -> Result<Self, ChunkReadingError> {
        let data = match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => Self::parse(bytes.into())?,
            Ok(_) => PumpData::default(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => PumpData::default(),
            Err(err) => return Err(ChunkReadingError::IoError(err)),
        };
        Ok(Self {
            path: path.to_path_buf(),
            data: PumpData {
                x: region.x,
                z: region.y,
                ..data
            },
            staged: false,
            unsynced: false,
        })
    }

    fn read_chunk(&self, index: usize) -> Result<Option<Bytes>, ChunkReadingError> {
        Ok(self.data.chunks.get(&index.to_string()).cloned())
    }

    fn decode_chunk(raw: Bytes) -> Result<Bytes, ChunkReadingError> {
        let decompressed = zrip::decompress_with_limit(&raw, MAX_DECOMPRESSED_CHUNK_BYTES)
            .map_err(|e| ChunkReadingError::IoError(std::io::Error::other(e)))?;
        Ok(decompressed.into())
    }

    fn encode_chunk(nbt: Bytes, _config: &()) -> Result<Bytes, ChunkWritingError> {
        let mut out = Vec::new();
        zstd::compress_append(&nbt, &mut out)
            .map_err(|e| ChunkWritingError::IoError(std::io::Error::other(e)))?;
        Ok(out.into())
    }

    fn stage_chunk(&mut self, index: usize, chunk: Bytes) {
        self.data.chunks.insert(index.to_string(), chunk);
        self.staged = true;
    }

    fn has_staged(&self) -> bool {
        self.staged
    }

    fn flush(&mut self, sync: bool) -> std::io::Result<()> {
        if !self.staged {
            if sync && self.unsynced {
                sync_file(&self.path)?;
                self.unsynced = false;
            }
            return Ok(());
        }
        let mut root = pumpkin_nbt::compound::NbtCompound::new();
        root.put_int("x", self.data.x);
        root.put_int("z", self.data.z);
        let mut chunks_comp = pumpkin_nbt::compound::NbtCompound::new();
        for (k, v) in &self.data.chunks {
            let i8_vec: Vec<i8> = v.iter().map(|&b| b as i8).collect();
            chunks_comp.put(k, pumpkin_nbt::tag::NbtTag::ByteArray(i8_vec.into()));
        }
        root.put_compound("chunks", chunks_comp);
        let bytes = pumpkin_nbt::Nbt::from(root).write_unnamed();
        write_file_atomically(&self.path, &bytes, sync)?;
        self.staged = false;
        self.unsynced = !sync;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn pump_file_roundtrip() {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("r.0.0.pump");

        let mut pump_file = PumpFile::open(&file_path, Vector2::new(0, 0)).unwrap();
        let nbt = Bytes::from_static(&[1, 2, 3]);
        pump_file.stage_chunk(0, PumpFile::encode_chunk(nbt.clone(), &()).unwrap());
        pump_file.flush(false).unwrap();

        let read_file = PumpFile::open(&file_path, Vector2::new(0, 0)).unwrap();
        assert_eq!(read_file.data.chunks.len(), 1);
        let raw = read_file.read_chunk(0).unwrap().unwrap();
        assert_eq!(PumpFile::decode_chunk(raw).unwrap(), nbt);
    }

    #[test]
    fn decodes_chunks_written_by_ruzstd() {
        // Written by ruzstd 0.9.1 `CompressionLevel::Fastest`, which saved
        // pump chunks before zrip. Its frames have no content size.
        const FRAME: [u8; 188] = [
            0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x38, 0x9d, 0x05, 0x00, 0xac, 0x04, 0x00, 0x7b, 0x78,
            0x3a, 0x30, 0x2c, 0x69, 0x64, 0x3a, 0x22, 0x6d, 0x69, 0x6e, 0x65, 0x63, 0x72, 0x61,
            0x66, 0x74, 0x3a, 0x73, 0x74, 0x6f, 0x6e, 0x65, 0x22, 0x7d, 0x7b, 0x78, 0x3a, 0x31,
            0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x31, 0x31, 0x31, 0x31, 0x35, 0x31,
            0x31, 0x31, 0x32, 0x32, 0x32, 0x32, 0x32, 0x35, 0x32, 0x32, 0x32, 0x32, 0x33, 0x33,
            0x33, 0x33, 0x33, 0x35, 0x33, 0x33, 0x33, 0x33, 0x34, 0x34, 0x34, 0x34, 0x34, 0x35,
            0x34, 0x34, 0x2f, 0xa8, 0xc1, 0xe9, 0xee, 0x7f, 0x07, 0x11, 0x8c, 0x20, 0x0c, 0x06,
            0x74, 0x3f, 0x11, 0xfc, 0x7f, 0x42, 0x00, 0xb7, 0x1f, 0x39, 0x4c, 0x1c, 0xaa, 0x73,
            0x69, 0x36, 0x14, 0xd4, 0x50, 0x68, 0xa8, 0x33, 0x34, 0x19, 0xde, 0x92, 0x2c, 0xbf,
            0xd2, 0x2a, 0x75, 0xab, 0x85, 0x12, 0x4e, 0x02, 0x26, 0x55, 0x52, 0x24, 0xf1, 0xc1,
            0x1e, 0xd8, 0xc1, 0x1c, 0x8c, 0x4e, 0xd4, 0x80, 0x0c, 0xc2, 0x80, 0x5d, 0x90, 0x05,
            0x8c, 0x08, 0x88, 0x7d, 0x58, 0x0e, 0xa3, 0xc7, 0x61, 0xd8, 0x85, 0x51, 0x98, 0x84,
            0x3d, 0xc2, 0xde, 0x96, 0xa6, 0x7c, 0xee, 0xfc, 0x88, 0x02, 0x7b, 0xb5, 0x8c, 0x82,
            0xef, 0xaa, 0xb7, 0x13, 0xa0, 0x0a,
        ];
        let expected: Vec<u8> = (0..48)
            .flat_map(|i| format!("{{x:{i},id:\"minecraft:stone\"}}").into_bytes())
            .collect();
        let decoded = PumpFile::decode_chunk(Bytes::from_static(&FRAME)).unwrap();
        assert_eq!(decoded, expected);
    }

    #[test]
    fn sync_flush_syncs_an_unsynced_write() {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("r.0.0.pump");
        let mut pump_file = PumpFile::open(&file_path, Vector2::new(0, 0)).unwrap();
        let nbt = Bytes::from_static(&[1, 2, 3]);
        pump_file.stage_chunk(0, PumpFile::encode_chunk(nbt, &()).unwrap());
        pump_file.flush(false).unwrap();

        // The sync opens the written file, so it fails once the file is gone.
        std::fs::remove_file(&file_path).unwrap();
        assert!(pump_file.flush(true).is_err());
    }
}
