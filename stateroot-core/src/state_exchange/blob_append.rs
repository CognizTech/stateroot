use std::io::{Read, Write};

use git2::{ObjectType, Oid, Repository};
use serde::Serialize;

use super::{format, ExchangeError};

/// A representation of a Git blob as an existing blob followed by a suffix.
/// A receiver first resolves the base within the same project, then checks
/// base length, suffix length, and the reconstructed target Git object ID.
/// Both IDs refer to the ordinary, complete Git objects, and the base must
/// remain reachable while the encoded object's storage refers to it.
#[derive(Debug, Serialize)]
pub struct BlobAppend {
    pub base_oid: String,
    pub oid: String,
    pub base_bytes: u64,
    pub bytes: u64,
}

/// Verify a complete, byte-exact prefix and write only the added bytes.
///
/// When the objects are unsuitable for this encoding, return `None` and
/// leave the writer untouched so the caller can send the complete object.
/// Encoded bytes belong in the caller's staged output until it has a result.
pub fn write_blob_append(
    repo: &Repository,
    base: Oid,
    tip: Oid,
    writer: &mut impl Write,
) -> Result<Option<BlobAppend>, ExchangeError> {
    let odb = repo.odb()?;
    let (base_size, base_kind) = odb.read_header(base)?;
    let (tip_size, tip_kind) = odb.read_header(tip)?;
    if base_kind != ObjectType::Blob
        || tip_kind != ObjectType::Blob
        || base_size == 0
        || base_size >= tip_size
        || tip_size as u64 > format::OBJECT_BYTES
    {
        return Ok(None);
    }

    let (mut old, _, _) = odb.reader(base)?;
    let (mut new, _, _) = odb.reader(tip)?;
    let mut old_buffer = [0; 64 * 1024];
    let mut new_buffer = [0; 64 * 1024];
    let mut remaining = base_size;
    while remaining != 0 {
        let amount = remaining.min(old_buffer.len());
        old.read_exact(&mut old_buffer[..amount])?;
        new.read_exact(&mut new_buffer[..amount])?;
        if old_buffer[..amount] != new_buffer[..amount] {
            return Ok(None);
        }
        remaining -= amount;
    }
    format::copy_exact(&mut new, writer, (tip_size - base_size) as u64)?;
    Ok(Some(BlobAppend {
        base_oid: base.to_string(),
        oid: tip.to_string(),
        base_bytes: base_size as u64,
        bytes: tip_size as u64,
    }))
}
