//! Symphonia 0.6 读取了 `BlockGroup` 的 `DiscardPadding`，但没有传给音频包。
//! 仅检查本地文件末尾的非交织单包组，同时匹配轨号和末包内容，不能确认时保留原样。

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub(super) fn opus_padding(path: &Path, track: u32, packet: &[u8]) -> Option<usize> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len().min(64 * 1024) as usize;
    file.seek(SeekFrom::End(-i64::try_from(len).ok()?)).ok()?;
    let mut tail = vec![0; len];
    file.read_exact(&mut tail).ok()?;
    tail.iter()
        .enumerate()
        .rev()
        .filter(|(_, id)| **id == 0xa0)
        .find_map(|(i, _)| group_padding(&tail[i + 1..], track, packet))
}

// EBML 变长无符号整数。首个 1 标识长度，不属于数值。
fn vint(input: &mut &[u8]) -> Option<usize> {
    let first = *input.first()?;
    let width = first.leading_zeros() as usize + 1;
    if width > 8 {
        return None;
    }
    let (bytes, rest) = input.split_at_checked(width)?;
    *input = rest;
    bytes[1..]
        .iter()
        .try_fold(usize::from(first & (0x7f >> (width - 1))), |n, &b| {
            n.checked_mul(256)?.checked_add(usize::from(b))
        })
}

fn element<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = vint(input)?;
    let (body, rest) = input.split_at_checked(len)?;
    *input = rest;
    Some(body)
}

fn group_padding(mut input: &[u8], track: u32, packet: &[u8]) -> Option<usize> {
    let mut group = element(&mut input)?;
    let mut matched = false;
    let mut padding = None;
    while !group.is_empty() {
        let width = group[0].leading_zeros() as usize + 1;
        if width > 4 {
            return None;
        }
        let (id, rest) = group.split_at_checked(width)?;
        group = rest;
        let mut data = element(&mut group)?;
        match id {
            [0xa1] => {
                // 相对时间戳占两字节，标志的第 1、2 位为 lacing。
                if vint(&mut data)? != track as usize
                    || data.get(2)? & 6 != 0
                    || data.get(3..)? != packet
                {
                    return None;
                }
                matched = true;
            }
            [0x75, 0xa2] => {
                // 负值表示裁剪开头，不能在末尾扣除。
                if data.len() > 8 || data.first()? & 0x80 != 0 {
                    return None;
                }
                let ns = data.iter().fold(0u64, |n, &b| (n << 8) | u64::from(b));
                if ns > 120_000_000 {
                    return None;
                }
                padding = Some(((ns * 48_000 + 500_000_000) / 1_000_000_000) as usize);
            }
            _ => {}
        }
    }
    matched.then_some(padding).flatten()
}

#[cfg(test)]
mod tests {
    use super::group_padding;

    #[test]
    fn discard_padding_requires_matching_track_and_packet() {
        let group = [
            0x8e, 0xa1, 0x85, 0x81, 0, 0, 0, 42, 0x75, 0xa2, 0x84, 0, 0xcd, 0xfe, 0x60,
        ];
        assert_eq!(group_padding(&group, 1, &[42]), Some(648));
        assert_eq!(group_padding(&group, 2, &[42]), None);
        assert_eq!(group_padding(&group, 1, &[43]), None);
        for n in 0..group.len() {
            assert_eq!(group_padding(&group[..n], 1, &[42]), None);
        }
    }
}
