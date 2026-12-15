//! Parses `diskutil` plists into [`DeviceInfo`]. Platform independent so it is unit-tested everywhere.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use plist::{Dictionary, Value};
use salvage_io::model::DeviceInfo;
use salvage_io::{Result, SalvageError};
use std::collections::BTreeMap;

pub(crate) fn parse_plist(bytes: &[u8], what: &str) -> Result<Dictionary> {
    Value::from_reader(std::io::Cursor::new(bytes))
        .ok()
        .and_then(Value::into_dictionary)
        .ok_or_else(|| SalvageError::Other(format!("cannot parse {what} output as a plist")))
}

fn str_of<'a>(d: &'a Dictionary, key: &str) -> Option<&'a str> {
    d.get(key).and_then(Value::as_string)
}

fn u64_of(d: &Dictionary, key: &str) -> Option<u64> {
    d.get(key).and_then(|v| {
        v.as_unsigned_integer()
            .or_else(|| v.as_signed_integer().and_then(|i| u64::try_from(i).ok()))
    })
}

fn bool_of(d: &Dictionary, key: &str) -> Option<bool> {
    d.get(key).and_then(Value::as_boolean)
}

fn dicts_of<'a>(d: &'a Dictionary, key: &str) -> impl Iterator<Item = &'a Dictionary> {
    d.get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_dictionary)
}

/// `disk4s2` -> `disk4`. None when the identifier is not a disk identifier.
pub(crate) fn whole_disk_of(identifier: &str) -> Option<String> {
    let rest = identifier.strip_prefix("disk")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let tail = &rest[digits.len()..];
    (tail.is_empty() || tail.starts_with('s')).then(|| format!("disk{digits}"))
}

/// Physical whole disks that back the volume described by a `diskutil info -plist` reply:
/// its own whole disk plus, for APFS, the physical stores of its container.
pub(crate) fn backing_disks(info: &Dictionary) -> Vec<String> {
    let mut disks = Vec::new();
    if let Some(parent) = str_of(info, "ParentWholeDisk").and_then(whole_disk_of) {
        disks.push(parent);
    }
    let stores = info
        .get("APFSPhysicalStores")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for store in stores.filter_map(Value::as_dictionary) {
        if let Some(d) = str_of(store, "APFSPhysicalStore").and_then(whole_disk_of) {
            disks.push(d);
        }
    }
    disks.sort();
    disks.dedup();
    disks
}

/// Physical whole-disk identifiers from `diskutil list -plist physical`.
pub(crate) fn physical_disk_ids(list: &Dictionary) -> Vec<String> {
    dicts_of(list, "AllDisksAndPartitions")
        .filter_map(|d| str_of(d, "DeviceIdentifier"))
        .filter_map(whole_disk_of)
        .collect()
}

/// Mount points per physical disk: plain partitions from `list -plist physical`, plus APFS
/// volumes from the synthesized container disks in `list -plist`, attributed to the
/// physical store that holds them.
pub(crate) fn mount_points_by_disk(
    physical: &Dictionary,
    all: &Dictionary,
) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for disk in dicts_of(physical, "AllDisksAndPartitions") {
        let Some(id) = str_of(disk, "DeviceIdentifier").and_then(whole_disk_of) else {
            continue;
        };
        let mounts = dicts_of(disk, "Partitions").filter_map(|p| str_of(p, "MountPoint"));
        out.entry(id).or_default().extend(mounts.map(str::to_owned));
    }
    for container in dicts_of(all, "AllDisksAndPartitions") {
        let volume_mounts: Vec<String> = dicts_of(container, "APFSVolumes")
            .filter_map(|v| str_of(v, "MountPoint"))
            .map(str::to_owned)
            .collect();
        if volume_mounts.is_empty() {
            continue;
        }
        for store in dicts_of(container, "APFSPhysicalStores") {
            if let Some(id) = str_of(store, "DeviceIdentifier").and_then(whole_disk_of) {
                out.entry(id)
                    .or_default()
                    .extend(volume_mounts.iter().cloned());
            }
        }
    }
    for mounts in out.values_mut() {
        mounts.sort();
        mounts.dedup();
    }
    out
}

pub(crate) fn device_from_info(
    info: &Dictionary,
    mount_points: Vec<String>,
    is_system: bool,
) -> Option<DeviceInfo> {
    let id = whole_disk_of(str_of(info, "DeviceIdentifier")?)?;
    let size = u64_of(info, "TotalSize")
        .or_else(|| u64_of(info, "Size"))
        .unwrap_or(0);
    if size == 0 {
        return None;
    }
    let bus = str_of(info, "BusProtocol").unwrap_or("").trim().to_owned();
    let internal = bool_of(info, "Internal").unwrap_or(false);
    let removable = bool_of(info, "RemovableMedia")
        .or_else(|| bool_of(info, "Removable"))
        .unwrap_or(false)
        || bool_of(info, "Ejectable").unwrap_or(false)
        || !internal;
    let model = str_of(info, "MediaName")
        .or_else(|| str_of(info, "IORegistryEntryName"))
        .unwrap_or("")
        .trim()
        .to_owned();
    Some(DeviceInfo {
        path: format!("/dev/{id}"),
        id,
        model: if model.is_empty() {
            "Unknown disk".into()
        } else {
            model
        },
        size,
        sector_size: u64_of(info, "DeviceBlockSize")
            .filter(|&s| s > 0)
            .and_then(|s| u32::try_from(s).ok())
            .unwrap_or(512),
        removable,
        bus: if bus.is_empty() {
            "Unknown".into()
        } else {
            bus
        },
        is_system,
        mount_points,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(xml_body: &str) -> Dictionary {
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd"><plist version="1.0"><dict>{xml_body}</dict></plist>"#
        );
        parse_plist(xml.as_bytes(), "test").unwrap()
    }

    #[test]
    fn whole_disk_extraction() {
        assert_eq!(whole_disk_of("disk4s2").as_deref(), Some("disk4"));
        assert_eq!(whole_disk_of("disk12").as_deref(), Some("disk12"));
        assert_eq!(whole_disk_of("disk3s1s1").as_deref(), Some("disk3"));
        assert_eq!(whole_disk_of("diskx"), None);
        assert_eq!(whole_disk_of("/dev/disk4"), None);
    }

    #[test]
    fn backing_disks_include_apfs_physical_stores() {
        let info = dict(
            r#"<key>ParentWholeDisk</key><string>disk3</string>
               <key>APFSPhysicalStores</key><array><dict><key>APFSPhysicalStore</key><string>disk0s2</string></dict></array>"#,
        );
        assert_eq!(backing_disks(&info), vec!["disk0", "disk3"]);
        assert!(backing_disks(&dict("")).is_empty());
    }

    #[test]
    fn mount_points_merge_partitions_and_apfs_volumes() {
        let physical = dict(
            r#"<key>AllDisksAndPartitions</key><array>
               <dict><key>DeviceIdentifier</key><string>disk0</string><key>Partitions</key><array>
                 <dict><key>DeviceIdentifier</key><string>disk0s2</string><key>Content</key><string>Apple_APFS</string></dict>
               </array></dict>
               <dict><key>DeviceIdentifier</key><string>disk4</string><key>Partitions</key><array>
                 <dict><key>DeviceIdentifier</key><string>disk4s1</string><key>MountPoint</key><string>/Volumes/USB</string></dict>
               </array></dict></array>"#,
        );
        let all = dict(
            r#"<key>AllDisksAndPartitions</key><array>
               <dict><key>DeviceIdentifier</key><string>disk3</string>
                 <key>APFSPhysicalStores</key><array><dict><key>DeviceIdentifier</key><string>disk0s2</string></dict></array>
                 <key>APFSVolumes</key><array><dict><key>DeviceIdentifier</key><string>disk3s1</string><key>MountPoint</key><string>/System/Volumes/Data</string></dict></array>
               </dict></array>"#,
        );
        assert_eq!(physical_disk_ids(&physical), vec!["disk0", "disk4"]);
        let m = mount_points_by_disk(&physical, &all);
        assert_eq!(m["disk0"], vec!["/System/Volumes/Data"]);
        assert_eq!(m["disk4"], vec!["/Volumes/USB"]);
    }

    #[test]
    fn device_from_info_maps_fields() {
        let info = dict(
            r#"<key>DeviceIdentifier</key><string>disk4</string><key>TotalSize</key><integer>16008609792</integer>
               <key>MediaName</key><string>SanDisk Cruzer</string><key>BusProtocol</key><string>USB</string>
               <key>Internal</key><false/><key>RemovableMedia</key><true/><key>DeviceBlockSize</key><integer>512</integer>"#,
        );
        let d = device_from_info(&info, vec!["/Volumes/USB".into()], false).unwrap();
        assert_eq!(
            (d.path.as_str(), d.id.as_str(), d.size, d.bus.as_str()),
            ("/dev/disk4", "disk4", 16008609792, "USB")
        );
        assert!(d.removable && !d.is_system);
        let internal = dict(
            r#"<key>DeviceIdentifier</key><string>disk0</string><key>Size</key><integer>500000000000</integer>
               <key>Internal</key><true/><key>RemovableMedia</key><false/>"#,
        );
        let d = device_from_info(&internal, vec![], true).unwrap();
        assert!(!d.removable && d.is_system);
        assert_eq!(d.model, "Unknown disk");
        assert!(device_from_info(
            &dict(r#"<key>DeviceIdentifier</key><string>disk9</string>"#),
            vec![],
            false
        )
        .is_none());
    }
}
