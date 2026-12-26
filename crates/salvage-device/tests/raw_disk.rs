//! Reads a whole drive through the real operating-system path and compares it with the image
//! the drive was made from. `scripts/smoke-macos.sh` runs it on a virtual disk; it only reads.
//!
//! `DRIVESALVAGE_TEST_DISK=/dev/disk4 DRIVESALVAGE_TEST_IMAGE=test.img \
//!     cargo test -p salvage-device --test raw_disk -- --ignored`

use salvage_io::model::DeviceInfo;

#[test]
#[ignore = "needs an attached virtual disk and permission to read it"]
fn raw_disk_matches_its_image() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let path = var("DRIVESALVAGE_TEST_DISK");
    let image = std::fs::read(var("DRIVESALVAGE_TEST_IMAGE")).expect("image");
    let source = salvage_device::open_device(&DeviceInfo {
        id: path.clone(),
        path,
        model: "test disk".into(),
        size: image.len() as u64,
        sector_size: 512,
        removable: true,
        bus: "Virtual".into(),
        is_system: false,
        mount_points: vec![],
    })
    .expect("open");
    assert_eq!(source.len(), image.len() as u64);

    // An odd size keeps offsets off sector boundaries, which raw drives refuse by themselves.
    let mut piece = vec![0u8; (1 << 20) + 13];
    for (n, want) in image.chunks(piece.len()).enumerate() {
        let offset = (n * piece.len()) as u64;
        let got = &mut piece[..want.len()];
        source.read_exact_at(offset, got).expect("read");
        assert!(got == want, "different bytes near offset {offset}");
    }
}
