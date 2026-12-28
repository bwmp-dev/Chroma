use super::*;

// Steam's v42 cache splits app records into shards. Each shard has an 80-byte
// index entry per app, followed by a shared key table and binary KeyValues.
pub(super) fn app_types(root: &Path) -> HashMap<u32, bool> {
    let mut types = HashMap::new();
    for path in
        files(&root.join("appcache/appinfo")).filter(|p| p.extension().is_some_and(|e| e == "vdf"))
    {
        if fs::metadata(&path).is_ok_and(|m| m.len() <= 8 * 1024 * 1024)
            && let Ok(data) = fs::read(path)
        {
            read_types(&data, &mut types);
        }
    }
    types
}

fn read_types(data: &[u8], types: &mut HashMap<u32, bool>) -> Option<()> {
    fn field(bytes: &[u8], offset: usize) -> Option<u32> {
        Some(u32::from_le_bytes(
            bytes.get(offset..offset + 4)?.try_into().ok()?,
        ))
    }
    if field(data, 0)? != 0x0756442a {
        return None;
    }
    let body = data.get(44..)?;
    let (index, body) = body.split_at_checked(field(data, 20)? as usize)?;
    let (keys, records) = body.split_at_checked(field(data, 28)? as usize)?;
    let key = keys
        .split(|&byte| byte == 0)
        .position(|name| name == b"type")? as u32;
    let mut tag = [1u8; 5];
    tag[1..].copy_from_slice(&key.to_le_bytes());
    for entry in index.as_chunks::<80>().0 {
        let id = field(entry, 0)?;
        let offset = field(entry, 4)? as usize;
        let size = field(entry, 8)? as usize;
        let Some(record) = records.get(offset..).and_then(|r| r.get(..size)) else {
            continue;
        };
        // Read the early common.type string only. Launch sections can contain other type keys.
        let Some(start) = record.windows(tag.len()).take(1024).position(|v| v == tag) else {
            continue;
        };
        let Some(kind) = record[start + tag.len()..].split(|&b| b == 0).next() else {
            continue;
        };
        if [b"game".as_slice(), b"demo", b"beta"]
            .iter()
            .any(|v| kind.eq_ignore_ascii_case(v))
        {
            types.insert(id, true);
        } else if [
            b"application".as_slice(),
            b"tool",
            b"music",
            b"dlc",
            b"config",
            b"video",
            b"hardware",
            b"advertising",
        ]
        .iter()
        .any(|v| kind.eq_ignore_ascii_case(v))
        {
            types.insert(id, false);
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filters_steam_applications_and_tolerates_short_shards() {
        let mut shard = vec![0u8; 44 + 160];
        let keys = b"appinfo\0type\0";
        let one = b"\x01\x01\0\0\0Application\0";
        let two = b"\x01\x01\0\0\0Game\0";
        for (offset, n) in [
            (0, 0x0756442a_u32),
            (20, 160),
            (28, keys.len() as u32),
            (44, 55),
            (52, one.len() as u32),
            (124, 100),
            (128, one.len() as u32),
            (132, two.len() as u32),
        ] {
            shard[offset..offset + 4].copy_from_slice(&n.to_le_bytes());
        }
        shard.extend(keys);
        shard.extend(one);
        shard.extend(two);
        let mut types = HashMap::new();
        for n in 0..shard.len() {
            read_types(&shard[..n], &mut types);
        }
        assert!(!types.contains_key(&100));
        read_types(&shard, &mut types);
        assert_eq!(types, HashMap::from([(55, false), (100, true)]));
    }
}
