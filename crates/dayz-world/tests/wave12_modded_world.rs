use dayz_world::economy::{
    CeMergeOutcome, CentralEconomySpawner, EconomyError, LootFlags, LootSpawnPolicy, LootTypeSpec,
    default_loot_bubbles_for_bounds, parse_modded_types_xml, register_modded_loot_types,
    register_modded_types_xml,
};
use dayz_world::replication_wire::{MissionHeaderMsg, merge_mission_addons};
use dayz_world::terrain::{TerrainError, TerrainHeightfield};
use dayz_world::wrp_loader::{WorldMapSpec, WrpLoadError, load_world_from_roots};
use std::path::PathBuf;

fn build_synthetic_wrp32(
    land_cols: u32,
    land_rows: u32,
    terrain_cols: u32,
    terrain_rows: u32,
    land_cell_size: f32,
    heights: &[f32],
) -> Vec<u8> {
    assert_eq!(heights.len(), (terrain_cols * terrain_rows) as usize);
    let mut v = b"OPRW".to_vec();
    v.extend_from_slice(&32u32.to_le_bytes());
    v.extend_from_slice(b"0FNE\x01\x00\x00\x00");
    v.push(0);
    v.extend_from_slice(&land_cols.to_le_bytes());
    v.extend_from_slice(&land_rows.to_le_bytes());
    v.extend_from_slice(&terrain_cols.to_le_bytes());
    v.extend_from_slice(&terrain_rows.to_le_bytes());
    v.extend_from_slice(&land_cell_size.to_bits().to_le_bytes());
    v.extend_from_slice(&[0, 0, 0, 0, 0]);
    v.extend_from_slice(&[0, 0, 0, 0, 0]);
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&[0, 0, 0, 0, 0]);
    v.extend_from_slice(&0u32.to_le_bytes());
    for &h in heights {
        v.extend_from_slice(&h.to_bits().to_le_bytes());
    }
    v
}

fn build_synthetic_pbo(members: &[(&str, u32, &[u8])]) -> Vec<u8> {
    let mut pbo = Vec::new();
    pbo.push(0);
    pbo.extend_from_slice(&0x5665_7273u32.to_le_bytes());
    pbo.extend_from_slice(&[0u8; 16]);
    pbo.extend_from_slice(b"prefix\0world\0\0");
    for (name, method, data) in members {
        pbo.extend_from_slice(name.as_bytes());
        pbo.push(0);
        pbo.extend_from_slice(&method.to_le_bytes());
        pbo.extend_from_slice(&0u32.to_le_bytes());
        pbo.extend_from_slice(&0u32.to_le_bytes());
        pbo.extend_from_slice(&0u32.to_le_bytes());
        pbo.extend_from_slice(&(data.len() as u32).to_le_bytes());
    }
    pbo.push(0);
    pbo.extend_from_slice(&[0u8; 20]);
    for (_, _, data) in members {
        pbo.extend_from_slice(data);
    }
    pbo
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("dayz_world_wave12_{}_{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn merge_mission_addons_deduplicates_case_insensitively_in_deterministic_order() {
    let base = vec![
        "DZ_Data".to_owned(),
        "DZ_Characters".to_owned(),
        "  ".to_owned(),
    ];
    let mod_addons = vec![
        "dz_data".to_owned(),
        "JM_CF_Scripts; VPPAdminTools ; ; dz_characters".to_owned(),
        "vppadmintools".to_owned(),
        "BadlandsND_World".to_owned(),
    ];

    let merged = merge_mission_addons(&base, &mod_addons);
    assert_eq!(
        merged,
        vec![
            "DZ_Data",
            "DZ_Characters",
            "JM_CF_Scripts",
            "VPPAdminTools",
            "BadlandsND_World",
        ]
    );

    let mut hdr = MissionHeaderMsg {
        add_ons: vec!["DZ_Data".to_owned(), "DZ_Characters".to_owned()],
        ..Default::default()
    };
    hdr.merge_addons(["JM_CF_Scripts", "VPPAdminTools", "dz_data"]);
    assert_eq!(
        hdr.add_ons,
        vec!["DZ_Data", "DZ_Characters", "JM_CF_Scripts", "VPPAdminTools"]
    );
}

#[test]
fn modded_types_xml_ce_registration_merges_and_spawns_on_custom_world() {
    let mut loot_table = vec![LootTypeSpec {
        name: "M4A1".to_owned(),
        nominal: 3,
        min: 1,
        lifetime: 14_400,
        restock: 1800,
        quantmin: -1,
        quantmax: -1,
        cost: 100,
        flags: LootFlags {
            count_in_map: true,
            ..Default::default()
        },
        category: Some("weapons".to_owned()),
        usages: vec!["Military".to_owned()],
        values: vec!["Tier3".to_owned()],
    }];

    // Modded types.xml overrides existing M4A1 case-insensitively and registers 2 new modded items.
    let mod_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
    <types>
        <!-- VPP & Badlands mod overlay -->
        <type name="m4a1">
            <nominal>5</nominal>
            <min>2</min>
            <lifetime>7200</lifetime>
            <restock>600</restock>
            <quantmin>-1</quantmin>
            <quantmax>-1</quantmax>
            <cost>100</cost>
            <flags count_in_cargo="1" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
            <category name="weapons"/>
            <usage name="Military"/>
            <value name="Tier3"/>
        </type>
        <type name="Badlands_Backpack">
            <nominal>4</nominal>
            <min>2</min>
            <lifetime>10800</lifetime>
            <flags count_in_map="1" crafted="0" deloot="0"/>
            <category name="containers"/>
            <usage name="Town"/>
            <value name="Tier2"/>
        </type>
        <type name="VPP_AdminAxe">
            <nominal>2</nominal>
            <lifetime>3600</lifetime>
        </type>
    </types>"#;

    let outcome = register_modded_types_xml(&mut loot_table, mod_xml).unwrap();
    assert_eq!(
        outcome,
        CeMergeOutcome {
            total: 3,
            added: 2,
            overridden: 1,
        }
    );
    assert_eq!(loot_table[0].nominal, 5);
    assert_eq!(loot_table[0].lifetime, 7200);
    assert!(loot_table[0].flags.count_in_cargo);
    assert_eq!(loot_table[1].name, "Badlands_Backpack");
    assert_eq!(loot_table[2].name, "VPP_AdminAxe");
    assert!(loot_table[2].flags.count_in_map);

    // Direct struct registration ignores empty classnames cleanly.
    let direct = register_modded_loot_types(
        &mut loot_table,
        vec![LootTypeSpec {
            name: "   ".to_owned(),
            nominal: 1,
            min: 0,
            lifetime: 100,
            restock: 0,
            quantmin: -1,
            quantmax: -1,
            cost: 100,
            flags: LootFlags {
                count_in_map: true,
                ..Default::default()
            },
            category: None,
            usages: Vec::new(),
            values: Vec::new(),
        }],
    );
    assert_eq!(
        direct,
        CeMergeOutcome {
            total: 3,
            added: 0,
            overridden: 0,
        }
    );

    // Fail closed on malformed modded types.xml snippets.
    assert!(matches!(
        parse_modded_types_xml("<other/>"),
        Err(EconomyError::InvalidTypesXml(_))
    ));
    assert!(matches!(
        parse_modded_types_xml("<types><type name=\"\"></type></types>"),
        Err(EconomyError::InvalidTypesXml(_))
    ));
    assert!(matches!(
        parse_modded_types_xml("<types><type name=\"X\"><nominal>NaN</nominal></type></types>"),
        Err(EconomyError::InvalidTypesXml(_))
    ));

    // Spawn all registered modded + vanilla CE loot cleanly across a custom world terrain.
    let tf = TerrainHeightfield::from_heights(64, 64, 64.0, vec![18.5; 64 * 64]).unwrap();
    let spec = WorldMapSpec::from_world_name("BadlandsND").with_expected_size_m(4096.0, 4096.0);
    let bounds = spec.validate_heightfield(&tf).unwrap();
    let bubbles = default_loot_bubbles_for_bounds(&spec.world_name, bounds);
    assert_eq!(bubbles.len(), 3);

    let plan = CentralEconomySpawner::spawn_initial_loot(
        &loot_table,
        &bubbles,
        Some(&tf),
        &LootSpawnPolicy::default(),
    )
    .unwrap();
    assert_eq!(plan.items.len(), 5 + 4 + 2);
    assert_eq!(plan.skipped_unplaceable, 0);
    for item in &plan.items {
        assert!(bounds.contains(item.position[0], item.position[2]));
        assert!((item.position[1] - 18.5).abs() < 1e-4);
    }
}

#[test]
fn custom_world_map_specs_validate_dimensions_and_load_from_roots() {
    // Stock ChernarusPlus defaults stay unchanged.
    let chernarus_default = WorldMapSpec::from_world_name("");
    assert_eq!(chernarus_default, WorldMapSpec::chernarus_plus());
    assert_eq!(chernarus_default.world_name, "ChernarusPlus");
    assert_eq!(chernarus_default.wrp_filename, "ChernarusPlus.wrp");
    assert_eq!(chernarus_default.expected_size_m, Some((15_360.0, 15_360.0)));

    let badlands = WorldMapSpec::from_world_name("BadlandsND");
    assert_eq!(badlands.world_name, "BadlandsND");
    assert_eq!(badlands.wrp_filename, "BadlandsND.wrp");
    assert!(badlands.expected_size_m.is_none());

    let mohawk = WorldMapSpec::from_world_name("maps\\MohawkValley.wrp");
    assert_eq!(mohawk.world_name, "MohawkValley");
    assert_eq!(mohawk.wrp_filename, "MohawkValley.wrp");

    // Validation catches mismatched dimensions when expected_size_m is configured.
    let small_tf = TerrainHeightfield::from_heights(16, 16, 64.0, vec![12.0; 16 * 16]).unwrap();
    assert!(badlands.validate_heightfield(&small_tf).is_ok());
    assert_eq!(
        chernarus_default.validate_heightfield(&small_tf),
        Err(TerrainError::InvalidDimensions)
    );
    let mohawk_sized = mohawk.clone().with_expected_size_m(1024.0, 1024.0);
    assert!(mohawk_sized.validate_heightfield(&small_tf).is_ok());

    // End-to-end WRP + PBO root resolution across ChernarusPlus + mod roots.
    let root = temp_test_dir("roots");
    let srv_addons = root.join("server").join("addons");
    let mod_addons = root.join("@BadlandsND").join("addons");
    let mohawk_dir = root.join("@MohawkValley");
    std::fs::create_dir_all(&srv_addons).unwrap();
    std::fs::create_dir_all(&mod_addons).unwrap();
    std::fs::create_dir_all(&mohawk_dir).unwrap();

    let heights = vec![42.25f32; 16];
    let wrp_bytes = build_synthetic_wrp32(2, 2, 4, 4, 128.0, &heights);
    let chernarus_pbo = build_synthetic_pbo(&[("world\\ChernarusPlus.wrp", 0, &wrp_bytes)]);
    let badlands_pbo = build_synthetic_pbo(&[("badlandsnd\\BadlandsND.wrp", 0, &wrp_bytes)]);
    std::fs::write(srv_addons.join("worlds_chernarusplus.pbo"), chernarus_pbo).unwrap();
    std::fs::write(mod_addons.join("badlandsnd_world.pbo"), badlands_pbo).unwrap();
    std::fs::write(mohawk_dir.join("MohawkValley.wrp"), &wrp_bytes).unwrap();

    let server_root = root.join("server");
    let badlands_root = root.join("@BadlandsND");
    let search = [
        server_root.as_path(),
        badlands_root.as_path(),
        mohawk_dir.as_path(),
    ];

    let loaded_chernarus = load_world_from_roots("", search).unwrap();
    assert_eq!(
        loaded_chernarus.member_name.as_deref(),
        Some("world\\ChernarusPlus.wrp")
    );
    assert_eq!(loaded_chernarus.heightfield.columns(), 4);

    let loaded_badlands = load_world_from_roots("BadlandsND", search).unwrap();
    assert_eq!(
        loaded_badlands.member_name.as_deref(),
        Some("badlandsnd\\BadlandsND.wrp")
    );
    assert!((loaded_badlands.heightfield.height_at(10.0, 10.0).unwrap() - 42.25).abs() < 1e-4);

    let loaded_mohawk = load_world_from_roots("MohawkValley", search).unwrap();
    assert_eq!(loaded_mohawk.member_name, None);
    assert_eq!(loaded_mohawk.heightfield.rows(), 4);

    assert!(matches!(
        load_world_from_roots("MissingCustomMap", search),
        Err(WrpLoadError::WrpMemberNotFound)
    ));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn dlc_aliases_and_rectangular_workshop_terrain_use_matching_members() {
    let root = temp_test_dir("dlc");
    let wrp = build_synthetic_wrp32(4, 2, 8, 4, 100.0, &[12.; 32]);
    for (alias, world, dir) in [
        ("Livonia", "Enoch", "bliss/addons"),
        ("Sakhalin", "Sakhal", "sakhal/addons"),
        ("Island", "Island", "!Workshop/@Island/Addons"),
    ] {
        let spec = WorldMapSpec::from_world_name(alias);
        assert_eq!(spec.world_name, world);
        let folder = root.join(dir);
        std::fs::create_dir_all(&folder).unwrap();
        let pbo = build_synthetic_pbo(&[
            ("other.wrp", 0, &[0; 16]),
            (&format!("map/{world}.WRP"), 0, &wrp),
        ]);
        let file = folder.join("MixedCase.PBO");
        std::fs::write(&file, pbo).unwrap();
        let workshop = root.join("!Workshop/@Island");
        let (loaded, source) = spec
            .load_from_roots([workshop.as_path(), root.as_path()])
            .unwrap();
        assert_eq!(source, file);
        let bounds = loaded.heightfield.world_bounds();
        assert_eq!((bounds.width(), bounds.depth()), (400., 200.));
        assert!(bounds.contains(399., 199.));
        assert!(!bounds.contains(199., 399.));
    }
    std::fs::remove_dir_all(root).unwrap();
}
