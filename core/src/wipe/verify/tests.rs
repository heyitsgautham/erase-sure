use super::*;

const TEXT: [u8; SECTOR] = {
    let mut sector = [b'a'; SECTOR];
    let mut i = 0;
    while i < SECTOR {
        sector[i] = b'a' + (i % 26) as u8;
        i += 1;
    }
    sector
};

fn noise() -> [u8; SECTOR] {
    let mut sector = [0u8; SECTOR];
    rand::thread_rng().fill_bytes(&mut sector);
    sector
}

#[test]
fn data_that_stayed_is_never_wiped_however_random_it_looks() {
    let encrypted = noise();
    for policy in [WipePolicy::Clear, WipePolicy::Purge] {
        assert!(!is_wiped(&policy, &TEXT, &TEXT));
        assert!(!is_wiped(&policy, &encrypted, &encrypted));
    }
}

#[test]
fn clear_demands_zeros_and_purge_demands_change_or_erased_flash() {
    let zeros = [0u8; SECTOR];
    let ones = [0xFFu8; SECTOR];

    assert!(is_wiped(&WipePolicy::Clear, &TEXT, &zeros));
    assert!(!is_wiped(&WipePolicy::Clear, &TEXT, &ones));
    assert!(!is_wiped(&WipePolicy::Clear, &TEXT, &noise()));

    for after in [zeros, ones, noise()] {
        assert!(is_wiped(&WipePolicy::Purge, &TEXT, &after));
    }
    assert!(is_wiped(&WipePolicy::Purge, &ones, &ones));
}

#[test]
fn sampling_prefers_the_sectors_that_hold_data() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("disk.img");
    // A quarter of the drive holds data, and the rest was never written.
    let mut image = TEXT.repeat(256);
    image.resize(1024 * SECTOR, 0);
    std::fs::write(&path, image).unwrap();

    let engine = NistAlignedWipe::new();
    let samples = engine.sample_sectors(path.to_str().unwrap(), 32).unwrap();

    assert_eq!(samples.len(), 32);
    let with_data = samples.iter().filter(|s| !is_blank(&s.before)).count();
    // 256 candidates at 1 in 4 give about 64, so 32 is far from the edge.
    assert_eq!(with_data, 32);
}

#[test]
fn one_surviving_sector_fails_the_wipe_and_so_does_no_evidence() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("disk.img");
    let device = path.to_str().unwrap();
    std::fs::write(&path, TEXT.repeat(4)).unwrap();
    let engine = NistAlignedWipe::new();
    let samples: Vec<_> = (0..4)
        .map(|i| Sample {
            offset: i * SECTOR as u64,
            before: TEXT,
        })
        .collect();

    let mut image = vec![0u8; 4 * SECTOR];
    std::fs::write(&path, &image).unwrap();
    assert!(engine
        .verify_wipe(device, &WipePolicy::Purge, &samples)
        .unwrap());
    assert!(!engine.verify_wipe(device, &WipePolicy::Purge, &[]).unwrap());

    image[3 * SECTOR..].copy_from_slice(&TEXT);
    std::fs::write(&path, &image).unwrap();
    assert!(!engine
        .verify_wipe(device, &WipePolicy::Purge, &samples)
        .unwrap());
}
