//! Zero-dependency Windows `.ico` -> `.res` compiler for `dayz-server.exe`.

use std::{
    env,
    fs,
    path::{Path, PathBuf},
};

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RES_MEMORY_FLAGS: u16 = 0x1030;
const LANG_EN_US: u16 = 0x0409;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir.join("../../assets/icon.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }

    let res_bytes = build_icon_res(&ico_path)
        .unwrap_or_else(|err| panic!("failed to compile {}: {err}", ico_path.display()));

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("dayz_server_icon.res");
    fs::write(&res_path, res_bytes)
        .unwrap_or_else(|err| panic!("failed to write {}: {err}", res_path.display()));

    println!(
        "cargo:rustc-link-arg-bin=dayz-server={}",
        res_path.display()
    );
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice: [u8; 2] = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| format!("unexpected EOF reading u16 at offset {offset}"))?
        .try_into()
        .unwrap();
    Ok(u16::from_le_bytes(slice))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| format!("unexpected EOF reading u32 at offset {offset}"))?
        .try_into()
        .unwrap();
    Ok(u32::from_le_bytes(slice))
}

fn push_res_entry(out: &mut Vec<u8>, type_id: u16, name_id: u16, flags: u16, lang: u16, data: &[u8]) {
    let data_len = u32::try_from(data.len()).expect("resource exceeds u32 length");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize for numeric TYPE + numeric NAME
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&type_id.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&name_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&lang.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

fn build_icon_res(ico_path: &Path) -> Result<Vec<u8>, String> {
    let ico = fs::read(ico_path).map_err(|e| format!("read error: {e}"))?;
    if ico.len() < 6 {
        return Err("ICO file smaller than 6-byte header".into());
    }
    let reserved = read_u16_le(&ico, 0)?;
    let kind = read_u16_le(&ico, 2)?;
    let count = read_u16_le(&ico, 4)?;
    if reserved != 0 || kind != 1 || count == 0 {
        return Err(format!(
            "invalid ICO header: reserved={reserved}, type={kind}, count={count}"
        ));
    }

    let dir_end = 6usize + usize::from(count) * 16;
    if ico.len() < dir_end {
        return Err("ICO file truncated in directory".into());
    }

    let mut res = Vec::with_capacity(ico.len() + 256);
    // Win32 32-bit .res leading null header
    push_res_entry(&mut res, 0, 0, 0, 0, &[]);

    let mut group_payload = Vec::with_capacity(6 + usize::from(count) * 14);
    group_payload.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group_payload.extend_from_slice(&1u16.to_le_bytes()); // idType (1 = icon)
    group_payload.extend_from_slice(&count.to_le_bytes()); // idCount

    for index in 0..usize::from(count) {
        let entry_offset = 6 + index * 16;
        let bytes_in_res = read_u32_le(&ico, entry_offset + 8)? as usize;
        let image_offset = read_u32_le(&ico, entry_offset + 12)? as usize;
        let image_end = image_offset
            .checked_add(bytes_in_res)
            .ok_or_else(|| "ICO entry offset overflow".to_owned())?;
        let image_bytes = ico
            .get(image_offset..image_end)
            .ok_or_else(|| format!("ICO entry {index} out of bounds"))?;

        let resource_id = u16::try_from(index + 1).map_err(|_| "too many icon entries".to_owned())?;
        push_res_entry(&mut res, RT_ICON, resource_id, RES_MEMORY_FLAGS, LANG_EN_US, image_bytes);

        // First 12 bytes of ICONDIRENTRY match GRPICONDIRENTRY prefix, followed by u16 resource ID.
        group_payload.extend_from_slice(&ico[entry_offset..entry_offset + 12]);
        group_payload.extend_from_slice(&resource_id.to_le_bytes());
    }

    push_res_entry(&mut res, RT_GROUP_ICON, 1, RES_MEMORY_FLAGS, LANG_EN_US, &group_payload);
    Ok(res)
}
