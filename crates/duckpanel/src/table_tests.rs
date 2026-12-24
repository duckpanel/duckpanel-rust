use super::*;

// Mach-O load commands and the macOS slot reuse and overflow rules.
#[cfg(target_os = "macos")]
#[test]
fn command_bounds() {
    let mut uuid = [0u8; 24];
    uuid[0] = 0x1b;
    uuid[4] = 24;
    assert_eq!(apple::commands(&uuid, 1).1.len(), 16);
    for n in [7, 8, 23] {
        assert!(apple::commands(&uuid[..n], 1).1.is_empty());
    }
    let mut short = vec![0; 12];
    short[4] = 4;
    short[8] = 8;
    short.extend(uuid);
    assert!(apple::commands(&short, 3).1.is_empty());
}

#[test]
fn oversized_id_is_absent() {
    let d = Details::new(Path::new("image"), &[1; 33], "arm64", false);
    assert_eq!(d.id_len, 0);
    assert_eq!(
        Details::new(Path::new("image"), &[1; 32], "arm64", false).id_len,
        32
    );
}

// Linux rebuilds the whole table on each scan and never removes one image.
#[cfg(target_os = "macos")]
#[test]
fn reuse_dead_slot() {
    let table = Table::new();
    let image = || Details::new(Path::new("image"), &[], "arm64", false);
    table.append(10, 20, image());
    table.append(30, 40, image());
    table.remove(10);
    assert_eq!(table.find(15), None);
    table.append(50, 60, image());
    assert_eq!(table.find(55), Some(0));
    assert_eq!(table.find(35), Some(1));
    assert_eq!(table.find(25), None);
    assert_eq!(table.count.load(Acquire), 2);
    // Simulate a signal interrupting a slot rewrite.
    table.version.fetch_add(1, SeqCst);
    assert_eq!(table.find(55), None);
}

#[test]
fn elf_notes() {
    let mut other = vec![
        3, 0, 0, 0, 1, 0, 0, 0, 3, 0, 0, 0, b'A', b'B', 0, 0, 9, 0, 0, 0,
    ];
    let good = [
        4, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, b'G', b'N', b'U', 0, 1, 2, 0, 0,
    ];
    let bad = &good[..17];
    assert_eq!(elf::build_id(bad), None);
    assert_eq!(elf::build_id(&good[..15]), None);
    other.extend(good);
    assert_eq!(
        [bad, other.as_slice()].into_iter().find_map(elf::build_id),
        Some(&[1, 2][..])
    );
}

#[test]
fn details_read_without_lock() {
    let table = Table::new();
    let image = Details::new(Path::new("/a/b/image"), &[7; 16], "arm64", true);
    table.append(10, 20, image);
    // A writer holding the lock does not block the signal-handler reader.
    let _writer = table.writer.lock().unwrap();
    let (base, d) = table.details(0).unwrap();
    assert_eq!(base, 10);
    assert_eq!(&d.name[..d.name_len], b"image");
    assert_eq!(&d.id[..d.id_len], &[7; 16]);
    assert!(d.in_app && d.arm64);
    assert!(table.details(1).is_none());
    // An odd generation means a rewrite is in progress: discard.
    table.version.fetch_add(1, SeqCst);
    assert!(table.details(0).is_none());
}

#[cfg(target_os = "macos")]
#[test]
fn stack_overflow_needs_the_fault_near_sp() {
    let (low, sp) = (0x10_0000_0000, 0x10_0000_2000);
    // In the guard area and right below sp: an overflow.
    assert!(apple::stack_overflow(low - 8, low, low + 64));
    assert!(apple::stack_overflow(low + 0x100, low, sp));
    // In the guard area but far from sp: a wild pointer.
    assert!(!apple::stack_overflow(low + 0x100, low, low + 0x40_0000));
    // Near sp but nowhere near the guard area.
    let high = low + 0x10_0000;
    assert!(!apple::stack_overflow(high - 16, low, high));
}
