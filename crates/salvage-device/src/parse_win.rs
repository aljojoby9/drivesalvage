//! Turns what Windows says about disks into [`DeviceInfo`], including the JSON of the
//! PowerShell `Get-Disk`/`Get-Partition` listing.
//! Platform independent so it is unit-tested everywhere.
#![cfg_attr(not(windows), allow(dead_code))]

use salvage_io::model::DeviceInfo;
use salvage_io::{Result, SalvageError};
use serde::{Deserialize, Deserializer};

/// Emits one JSON array; `@()` forces arrays because PowerShell unwraps single items.
pub(crate) const LIST_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$out = @(Get-Disk | ForEach-Object {
  $d = $_
  $letters = @(Get-Partition -DiskNumber $d.Number -ErrorAction SilentlyContinue |
    Where-Object { $_.DriveLetter } | ForEach-Object { [string]$_.DriveLetter })
  $removable = $false
  foreach ($l in $letters) {
    $v = Get-Volume -DriveLetter $l -ErrorAction SilentlyContinue
    if ($v -and $v.DriveType -eq 'Removable') { $removable = $true }
  }
  [pscustomobject]@{
    Number = [int]$d.Number; FriendlyName = [string]$d.FriendlyName; Size = [uint64]$d.Size
    LogicalSectorSize = [int]$d.LogicalSectorSize; BusType = [string]$d.BusType
    IsSystem = [bool]$d.IsSystem; IsBoot = [bool]$d.IsBoot; DriveLetters = $letters; Removable = $removable
  }
})
ConvertTo-Json -InputObject $out -Depth 3 -Compress
"#;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct RawDisk {
    pub number: u32,
    pub friendly_name: Option<String>,
    pub size: Option<u64>,
    pub logical_sector_size: Option<u32>,
    pub bus_type: Option<String>,
    pub is_system: Option<bool>,
    pub is_boot: Option<bool>,
    #[serde(default, deserialize_with = "one_or_many")]
    pub drive_letters: Vec<String>,
    pub removable: Option<bool>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany<T> {
    Many(Vec<T>),
    One(T),
}

fn one_or_many<'de, D, T>(d: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(match Option::<OneOrMany<T>>::deserialize(d)? {
        None => Vec::new(),
        Some(OneOrMany::Many(v)) => v,
        Some(OneOrMany::One(x)) => vec![x],
    })
}

pub(crate) fn parse_disks(stdout: &[u8]) -> Result<Vec<DeviceInfo>> {
    let text = String::from_utf8_lossy(stdout);
    let text = text.trim().trim_start_matches('\u{feff}');
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let raw: OneOrMany<RawDisk> = serde_json::from_str(text).map_err(|e| {
        SalvageError::Other(format!(
            "cannot parse disk list from PowerShell: {e}; output began: {}",
            head(text)
        ))
    })?;
    let raw = match raw {
        OneOrMany::Many(v) => v,
        OneOrMany::One(x) => vec![x],
    };
    Ok(to_devices(raw))
}

pub(crate) fn to_devices(mut disks: Vec<RawDisk>) -> Vec<DeviceInfo> {
    disks.sort_by_key(|d| d.number);
    disks.into_iter().filter_map(to_device).collect()
}

/// The words `Get-Disk` uses for the storage bus types of the Windows driver headers.
pub(crate) fn bus_name(code: i32) -> &'static str {
    match code {
        1 => "SCSI",
        2 => "ATAPI",
        3 => "ATA",
        4 => "1394",
        5 => "SSA",
        6 => "Fibre Channel",
        7 => "USB",
        8 => "RAID",
        9 => "iSCSI",
        10 => "SAS",
        11 => "SATA",
        12 => "SD",
        13 => "MMC",
        15 => "File Backed Virtual",
        16 => "Storage Spaces",
        17 => "NVMe",
        _ => "Unknown",
    }
}

fn head(text: &str) -> String {
    text.chars().take(120).collect()
}

fn to_device(d: RawDisk) -> Option<DeviceInfo> {
    let size = d.size.unwrap_or(0);
    // Empty card-reader slots report no capacity; there is nothing to image.
    if size == 0 {
        return None;
    }
    let bus = d.bus_type.unwrap_or_default().trim().to_owned();
    let removable_bus = ["usb", "sd", "mmc"]
        .iter()
        .any(|b| bus.eq_ignore_ascii_case(b));
    let model = d.friendly_name.unwrap_or_default().trim().to_owned();
    let mut mount_points: Vec<String> = d
        .drive_letters
        .iter()
        .filter_map(|l| l.trim().chars().next())
        .filter(char::is_ascii_alphabetic)
        .map(|c| format!("{}:", c.to_ascii_uppercase()))
        .collect();
    mount_points.sort();
    mount_points.dedup();
    Some(DeviceInfo {
        path: format!(r"\\.\PhysicalDrive{}", d.number),
        id: d.number.to_string(),
        model: if model.is_empty() {
            "Unknown disk".to_owned()
        } else {
            model
        },
        size,
        sector_size: d.logical_sector_size.filter(|&s| s > 0).unwrap_or(512),
        removable: removable_bus || d.removable.unwrap_or(false),
        bus: if bus.is_empty() {
            "Unknown".to_owned()
        } else {
            bus
        },
        is_system: d.is_system.unwrap_or(false) || d.is_boot.unwrap_or(false),
        mount_points,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_array_and_normalises() {
        let json = br#"[
          {"Number":1,"FriendlyName":"SanDisk Ultra ","Size":31914983424,"LogicalSectorSize":512,
           "BusType":"USB","IsSystem":false,"IsBoot":false,"DriveLetters":["e"],"Removable":false},
          {"Number":0,"FriendlyName":"Samsung SSD","Size":512110190592,"LogicalSectorSize":512,
           "BusType":"NVMe","IsSystem":true,"IsBoot":true,"DriveLetters":["C","D"],"Removable":false},
          {"Number":3,"FriendlyName":"Card Reader","Size":0,"LogicalSectorSize":512,"BusType":"USB",
           "IsSystem":false,"IsBoot":false,"DriveLetters":[],"Removable":true}
        ]"#;
        let devs = parse_disks(json).unwrap();
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].id, "0");
        assert!(devs[0].is_system && !devs[0].removable);
        assert_eq!(devs[0].mount_points, vec!["C:", "D:"]);
        assert_eq!(devs[1].path, r"\\.\PhysicalDrive1");
        assert_eq!(devs[1].model, "SanDisk Ultra");
        assert!(devs[1].removable);
        assert_eq!(devs[1].mount_points, vec!["E:"]);
    }

    #[test]
    fn tolerates_single_object_scalar_letters_nulls_and_bom() {
        let json =
            "\u{feff}{\"Number\":2,\"FriendlyName\":null,\"Size\":1000,\"LogicalSectorSize\":4096,\
                    \"BusType\":\"SD\",\"DriveLetters\":\"F\",\"Removable\":null}";
        let devs = parse_disks(json.as_bytes()).unwrap();
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].model, "Unknown disk");
        assert_eq!(devs[0].sector_size, 4096);
        assert!(devs[0].removable);
        assert_eq!(devs[0].mount_points, vec!["F:"]);
    }

    #[test]
    fn empty_and_garbage() {
        assert!(parse_disks(b"  \r\n").unwrap().is_empty());
        assert!(parse_disks(b"[]").unwrap().is_empty());
        assert!(parse_disks(b"Get-Disk : access denied").is_err());
    }
}
