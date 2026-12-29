use std::path::Path;

fn main() {
    slint_build::compile("ui/app.slint").expect("Slint build failed");
    embed_icon(Path::new("installer/inotch.ico"));
}

/// Links `ico` into the exe as icon resource 1 (Explorer, taskbar, Start menu,
/// window title bars). The MSVC linker takes a compiled resource (.res) file
/// directly, so this writes one without needing the resource compiler.
fn embed_icon(ico: &Path) {
    println!("cargo:rerun-if-changed={}", ico.display());
    let data = std::fs::read(ico).expect("read icon");
    let u16_at = |i: usize| u16::from_le_bytes([data[i], data[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
    assert!(u16_at(2) == 1, "not an .ico file");
    let count = u16_at(4) as usize;

    let mut res = Vec::new();
    // A .res file starts with an empty entry.
    push_entry(&mut res, 0, 0, &[]);
    // One RT_ICON per image, then the RT_GROUP_ICON directory that lists them.
    let mut group = Vec::new();
    group.extend_from_slice(&[0, 0, 1, 0]);
    group.extend_from_slice(&(count as u16).to_le_bytes());
    for n in 0..count {
        let e = 6 + n * 16;
        let (size, offset) = (u32_at(e + 8) as usize, u32_at(e + 12) as usize);
        let id = (n + 1) as u16;
        push_entry(&mut res, 3, id, &data[offset..offset + size]);
        group.extend_from_slice(&data[e..e + 12]); // width, height, colours, reserved, planes, bit count, size
        group.extend_from_slice(&id.to_le_bytes());
    }
    push_entry(&mut res, 14, 1, &group);

    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("inotch-icon.res");
    std::fs::write(&out, res).expect("write .res");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

/// One resource with numeric type and name, language en-US.
fn push_entry(res: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
    res.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    res.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    res.extend_from_slice(&[0xFF, 0xFF]);
    res.extend_from_slice(&kind.to_le_bytes());
    res.extend_from_slice(&[0xFF, 0xFF]);
    res.extend_from_slice(&name.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    let flags: u16 = if kind == 0 { 0 } else { 0x1010 }; // moveable, discardable
    res.extend_from_slice(&flags.to_le_bytes());
    let language: u16 = if kind == 0 { 0 } else { 0x0409 };
    res.extend_from_slice(&language.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes()); // Version
    res.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    res.extend_from_slice(data);
    while !res.len().is_multiple_of(4) {
        res.push(0);
    }
}
