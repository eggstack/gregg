//! Linux mountinfo parsing, filtering, and native capacity collection.

use std::collections::HashMap;
use std::path::Path;

use crate::drives::{normalize_with_limits, DriveCandidate};
use crate::error::CollectError;
use crate::linux::source::{ProcSource, RawStatvfs};
use crate::model::{CollectionLimits, DriveMetrics};

#[derive(Debug, Clone, PartialEq, Eq)]
struct MountRecord {
    device: String,
    root: String,
    mount_point: String,
    filesystem_type: String,
    source: String,
}

const EXCLUDED_FILESYSTEMS: &[&str] = &[
    "proc",
    "sysfs",
    "devpts",
    "cgroup",
    "cgroup2",
    "securityfs",
    "debugfs",
    "tracefs",
    "configfs",
    "pstore",
    "efivarfs",
    "mqueue",
    "hugetlbfs",
    "bpf",
    "fusectl",
    "tmpfs",
    "devtmpfs",
    "ramfs",
    "overlay",
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "sshfs",
    "fuse.sshfs",
    "9p",
    "ceph",
    "glusterfs",
    "afs",
];

fn excluded_filesystem(filesystem_type: &str) -> bool {
    EXCLUDED_FILESYSTEMS.contains(&filesystem_type)
        || filesystem_type == "autofs"
        || filesystem_type == "fuse"
        || filesystem_type.starts_with("fuse.")
}

fn decode_mountinfo(value: &str) -> Option<String> {
    let mut result = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            result.push(ch);
            continue;
        }
        let code: String = chars.by_ref().take(3).collect();
        let decoded = match code.as_str() {
            "040" => ' ',
            "011" => '\t',
            "012" => '\n',
            "134" => '\\',
            _ if code.len() < 3 => {
                // A truncated escape sequence at end of input must not
                // discard the whole mount entry; keep the raw characters
                // so the drive still appears in metrics.
                tracing::warn!(
                    escape = ?code,
                    "truncated mountinfo octal escape; keeping raw characters"
                );
                result.push('\\');
                result.push_str(&code);
                continue;
            }
            _ => {
                tracing::warn!(
                    escape = ?code,
                    "unrecognized mountinfo octal escape; skipping mount entry"
                );
                return None;
            }
        };
        result.push(decoded);
    }
    Some(result)
}

fn parse_mountinfo_line(line: &str) -> Option<MountRecord> {
    let (left, right) = line.split_once(" - ")?;
    let mut left_iter = left.split_whitespace();
    let device = left_iter.nth(2)?.to_string();
    let root = decode_mountinfo(left_iter.next()?)?;
    let mount_point = decode_mountinfo(left_iter.next()?)?;
    // Skip remaining left fields without collecting.
    let mut right_iter = right.split_whitespace();
    let filesystem_type = right_iter.next()?.to_string();
    let source = decode_mountinfo(right_iter.next()?)?;
    // Validate minimum field counts (6 left, 2 right) without Vecs.
    // device/root/mount consumed above; ensure at least 3 more left fields
    // existed by checking the original split count cheaply.
    if left.split_whitespace().count() < 6 || right.split_whitespace().count() < 2 {
        return None;
    }
    Some(MountRecord {
        device,
        root,
        mount_point,
        filesystem_type,
        source,
    })
}

fn eligible(record: &MountRecord) -> bool {
    !excluded_filesystem(record.filesystem_type.as_str())
        && !record.mount_point.is_empty()
        && !record.mount_point.starts_with("/proc/")
}

fn preferred(left: &MountRecord, right: &MountRecord) -> bool {
    let left_rank = (left.mount_point != "/", left.root != "/");
    let right_rank = (right.mount_point != "/", right.root != "/");
    left_rank < right_rank
        || (left_rank == right_rank
            && (left.mount_point.len(), left.mount_point.as_str())
                < (right.mount_point.len(), right.mount_point.as_str()))
}

fn identity(record: &MountRecord) -> String {
    if record.device != "0:0" {
        return record.device.clone();
    }
    format!(
        "synthetic:{}:{}:{}:{}",
        record.filesystem_type, record.source, record.root, record.mount_point
    )
}

fn capacity(stats: RawStatvfs) -> Option<(u64, u64, u64)> {
    let unit = (stats.fragment_size != 0)
        .then_some(stats.fragment_size)
        .or_else(|| (stats.block_size != 0).then_some(stats.block_size))?;
    let total = stats.blocks.checked_mul(unit)?;
    let free = stats.free_blocks.checked_mul(unit)?;
    let available = stats.available_blocks.checked_mul(unit)?;
    (total > 0 && free <= total && available <= total).then_some((total, free, available))
}

/// Collect drives using explicit limits.
pub fn collect_with_limits(
    source: &ProcSource,
    limits: &CollectionLimits,
) -> Result<Vec<DriveMetrics>, CollectError> {
    let raw = source.read_mountinfo()?;
    let mut selected: HashMap<String, (usize, MountRecord)> = HashMap::new();
    for (index, line) in raw.split(|byte| *byte == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Ok(line) = std::str::from_utf8(line) else {
            tracing::warn!(
                record = index,
                "mountinfo record is not valid UTF-8; skipping"
            );
            continue;
        };
        let Some(record) = parse_mountinfo_line(line) else {
            continue;
        };
        if !eligible(&record) {
            continue;
        }
        let key = identity(&record);
        match selected.get(&key) {
            Some((_, current)) if !preferred(&record, current) => {}
            _ => {
                selected.insert(key, (index, record));
            }
        }
    }

    // A mount point can be covered by stacked mounts from different devices;
    // both survive identity selection, but the wire requires one drive per
    // name. mountinfo lists lower mounts before the mount that covers them, so
    // the highest index for a mount point is the visible (topmost) one.
    let mut selected: Vec<(usize, String, MountRecord)> = selected
        .into_iter()
        .map(|(key, (index, record))| (index, key, record))
        .collect();
    selected.sort_by_key(|(index, _, _)| *index);
    let mut topmost_by_mount = HashMap::new();
    for (position, (_, _, record)) in selected.iter().enumerate() {
        topmost_by_mount.insert(record.mount_point.clone(), position);
    }

    let mut candidates = Vec::new();
    for (position, (_, key, record)) in selected.into_iter().enumerate() {
        if topmost_by_mount.get(&record.mount_point) != Some(&position) {
            continue;
        }
        let path = Path::new(&record.mount_point);
        let Ok(stats) = source.statvfs(path) else {
            continue;
        };
        let Some((total, free, available)) = capacity(stats) else {
            tracing::warn!(
                mount_point = %record.mount_point,
                "statvfs reported zero block size or overflowing capacity; skipping drive"
            );
            continue;
        };
        candidates.push(DriveCandidate {
            identity: key,
            name: record.mount_point,
            total_bytes: total,
            total_free_bytes: free,
            available_bytes: available,
        });
    }
    Ok(normalize_with_limits(candidates, limits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::source::{MemorySource, RawStatvfs};
    use std::sync::Arc;

    const MOUNTS: &str = "42 1 8:1 / / rw - ext4 /dev/sda1 rw\n43 1 8:1 / /mnt/root rw - ext4 /dev/sda1 rw\n44 1 8:2 /home /home rw - xfs /dev/sda2 rw\n45 1 0:0 / /tmp/foo\\040bar rw - tmpfs tmpfs rw\n46 1 8:3 / /net rw - nfs server:/x rw\n";

    #[test]
    fn parses_filters_deduplicates_and_sorts() {
        let source = MemorySource::new()
            .with_file("/proc/self/mountinfo", MOUNTS)
            .with_logical_cores(2);
        let mut source = ProcSource::for_source(Arc::new(source));
        source.memory_source_mut().unwrap().add_statvfs(
            "/",
            RawStatvfs {
                blocks: 10,
                free_blocks: 3,
                available_blocks: 3,
                fragment_size: 100,
                block_size: 100,
            },
        );
        source.memory_source_mut().unwrap().add_statvfs(
            "/home",
            RawStatvfs {
                blocks: 20,
                free_blocks: 4,
                available_blocks: 4,
                fragment_size: 100,
                block_size: 100,
            },
        );
        let drives = collect_with_limits(&source, &CollectionLimits::gregg_defaults()).unwrap();
        assert_eq!(
            drives
                .iter()
                .map(|drive| drive.name.as_str())
                .collect::<Vec<_>>(),
            ["/", "/home"]
        );
        assert_eq!(drives[0].used_bytes, 700);
    }

    #[test]
    fn stacked_mounts_emit_only_the_topmost_mount_point() {
        let source = MemorySource::new()
            .with_file(
                "/proc/self/mountinfo",
                "42 1 0:20 / / rw - overlay overlay rw\n43 1 8:1 / / rw - ext4 /dev/sda1 rw\n",
            )
            .with_logical_cores(1);
        let mut source = ProcSource::for_source(Arc::new(source));
        source.memory_source_mut().unwrap().add_statvfs(
            "/",
            RawStatvfs {
                blocks: 100,
                free_blocks: 40,
                available_blocks: 25,
                fragment_size: 1,
                block_size: 1,
            },
        );
        let drives = collect_with_limits(&source, &CollectionLimits::gregg_defaults()).unwrap();
        assert_eq!(drives.len(), 1);
        assert_eq!(drives[0].name, "/");
    }

    #[test]
    fn malformed_lines_are_skipped_and_capacity_is_checked() {
        let source = MemorySource::new()
            .with_file(
                "/proc/self/mountinfo",
                "bad\n1 1 8:1 / / rw - ext4 /dev/sda rw\n",
            )
            .with_logical_cores(1);
        let mut source = ProcSource::for_source(Arc::new(source));
        source.memory_source_mut().unwrap().add_statvfs(
            "/",
            RawStatvfs {
                blocks: u64::MAX,
                free_blocks: 0,
                available_blocks: 0,
                fragment_size: 2,
                block_size: 1,
            },
        );
        assert_eq!(
            collect_with_limits(&source, &CollectionLimits::gregg_defaults()).unwrap(),
            []
        );
    }

    #[test]
    fn non_utf8_records_are_skipped_without_dropping_valid_drives() {
        let mut mountinfo = b"42 1 8:1 / / rw - ext4 /dev/sda1 rw\n".to_vec();
        mountinfo.extend_from_slice(b"43 1 8:9 / /broken rw - ext4 /dev/bad\xffsource rw\n");
        mountinfo.extend_from_slice(b"44 1 8:2 / /home rw - xfs /dev/sda2 rw\n");
        let source = MemorySource::new()
            .with_bytes("/proc/self/mountinfo", mountinfo)
            .with_logical_cores(1);
        let mut source = ProcSource::for_source(Arc::new(source));
        for path in ["/", "/home"] {
            source.memory_source_mut().unwrap().add_statvfs(
                path,
                RawStatvfs {
                    blocks: 100,
                    free_blocks: 40,
                    available_blocks: 25,
                    fragment_size: 1,
                    block_size: 1,
                },
            );
        }
        let drives = collect_with_limits(&source, &CollectionLimits::gregg_defaults()).unwrap();
        assert_eq!(
            drives
                .iter()
                .map(|drive| drive.name.as_str())
                .collect::<Vec<_>>(),
            ["/", "/home"]
        );
    }

    #[test]
    fn truncated_escape_keeps_raw_characters_instead_of_dropping_entry() {
        // A truncated escape at end of input must survive as literal
        // characters so the mount entry is not silently discarded.
        assert_eq!(decode_mountinfo("/mnt\\04"), Some(String::from("/mnt\\04")));
        assert_eq!(decode_mountinfo("/tmp/x\\"), Some(String::from("/tmp/x\\")));
    }

    #[test]
    fn preserves_total_free_and_caller_available_separately() {
        let source = MemorySource::new()
            .with_file("/proc/self/mountinfo", MOUNTS)
            .with_logical_cores(1);
        let mut source = ProcSource::for_source(Arc::new(source));
        source.memory_source_mut().unwrap().add_statvfs(
            "/",
            RawStatvfs {
                blocks: 100,
                free_blocks: 40,
                available_blocks: 25,
                fragment_size: 1,
                block_size: 1,
            },
        );

        let drive = collect_with_limits(&source, &CollectionLimits::gregg_defaults())
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(drive.used_bytes, 60);
        assert_eq!(drive.total_bytes, 100);
        assert_eq!(drive.available_bytes, Some(25));
    }
}
