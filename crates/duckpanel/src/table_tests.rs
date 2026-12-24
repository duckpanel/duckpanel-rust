use super::*;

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
