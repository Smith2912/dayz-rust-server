use dayz_config::{
    ArrayElementValue, ConfigPackage, DeclaredChildKind, DeclaredValue, QueryErrorKind,
    QueryLimits, SourceKind,
};

#[test]
#[ignore = "requires explicit DAYZ_CHARACTERS_PBO"]
fn pinned_characters_declared_vehicle_children() {
    let bytes = std::fs::read(std::env::var_os("DAYZ_CHARACTERS_PBO").unwrap()).unwrap();
    let package = ConfigPackage::from_bytes(bytes).unwrap();
    assert_eq!(package.identity().kind, SourceKind::Characters);
    assert_eq!(package.identity().member_span, 1939..188337);
    let view = package.compiled_view();
    let limits = QueryLimits::default();
    let children = view.children_declared(&[b"CfgVehicles"], limits).unwrap();
    assert_eq!(children.children.len(), 36);
    assert_eq!(children.children[0].name.bytes, b"AllVehicles");
    assert_eq!(children.children[0].kind, DeclaredChildKind::ExternalClass);
    assert_eq!(children.children[0].record_span, 1676..1689);
    assert_eq!(children.children[1].name.bytes, b"Man");
    assert_eq!(children.children[1].kind, DeclaredChildKind::Class);
    assert_eq!(children.children[1].record_span, 1689..1698);
    let man = view
        .query_declared(&[b"CfgVehicles", b"Man"], limits)
        .unwrap();
    let DeclaredValue::ClassRef(man) = man.value.value else {
        panic!("Man must be a concrete class")
    };
    assert_eq!(man.inheritance.bytes, b"AllVehicles");
    let survivor = view
        .query_declared(&[b"CfgVehicles", b"SurvivorBase"], limits)
        .unwrap();
    let DeclaredValue::ClassRef(survivor) = survivor.value.value else {
        panic!("SurvivorBase must be a concrete class")
    };
    assert_eq!(survivor.inheritance.bytes, b"Man");
    let ranges = view
        .query_declared(&[b"CfgVehicles", b"SurvivorBase", b"VoNRanges"], limits)
        .unwrap();
    assert_eq!(ranges.value.record_span, 2944..2971);
    let DeclaredValue::ScalarArray(ranges) = ranges.value.value else {
        panic!("expected numeric array")
    };
    assert_eq!(
        ranges.iter().map(|v| &v.value).collect::<Vec<_>>(),
        vec![
            &ArrayElementValue::F32Bits(0x41000000),
            &ArrayElementValue::F32Bits(0x41f00000),
            &ArrayElementValue::F32Bits(0x42700000)
        ]
    );
    assert_eq!(
        ranges
            .iter()
            .map(|v| v.encoded_span.clone())
            .collect::<Vec<_>>(),
        vec![2956..2961, 2961..2966, 2966..2971]
    );
    let material = view
        .query_declared(
            &[
                b"CfgVehicles",
                b"SurvivorMale_Base",
                b"Lifespan",
                b"Beard",
                b"mat",
            ],
            limits,
        )
        .unwrap();
    let DeclaredValue::StringArray(material) = material.value.value else {
        panic!("beard mat must be a string array")
    };
    assert_eq!(material.len(), 6);
    assert_eq!(
        material[0].bytes,
        b"#(argb,8,8,3)color(0.15,0.15,0.15,1.0,CO)"
    );
    assert_eq!(material[0].encoded_span, 140959..141001);
    assert_eq!(
        material[1].bytes,
        b"dz\\characters\\heads\\data\\hhl_dummy_skin_material.rvmat"
    );
    assert_eq!(material[1].encoded_span, 141002..141057);
    for (name, span, expected) in [
        (
            b"mat_normal".as_slice(),
            142460..142521,
            b"dz\\characters\\heads\\data\\m_adam\\hhl_m_adam_body_shaved.rvmat".as_slice(),
        ),
        (
            b"mat_blood".as_slice(),
            142533..142599,
            b"dz\\characters\\heads\\data\\m_adam\\hhl_m_adam_body_bloodyhands.rvmat".as_slice(),
        ),
    ] {
        let v = view
            .query_declared(
                &[b"CfgVehicles", b"SurvivorM_Mirek", b"BloodyHands", name],
                limits,
            )
            .unwrap();
        assert_eq!(v.value.value_span, span);
        assert_eq!(v.value.value, DeclaredValue::StringBytes(expected));
    }
    let ext = view
        .query_declared(&[b"CfgVehicles", b"AllVehicles"], limits)
        .unwrap();
    assert_eq!(ext.value.value, DeclaredValue::ExternalClass);
    assert_eq!(
        view.children_declared(&[b"CfgVehicles", b"AllVehicles"], limits)
            .unwrap_err()
            .kind,
        QueryErrorKind::KindMismatch
    );
}

#[test]
#[ignore = "requires explicit DAYZ_CHARACTERS_PBO"]
fn pinned_male_beard_query() {
    let package = ConfigPackage::from_bytes(
        std::fs::read(std::env::var_os("DAYZ_CHARACTERS_PBO").unwrap()).unwrap(),
    )
    .unwrap();
    let r = package
        .compiled_view()
        .query_declared(
            &[
                b"CfgVehicles",
                b"SurvivorMale_Base",
                b"Lifespan",
                b"Beard",
                b"mat",
            ],
            QueryLimits::default(),
        )
        .unwrap();
    let DeclaredValue::StringArray(v) = r.value.value else {
        panic!("not a string array")
    };
    assert_eq!(v.len(), 6);
}

// Expected values and member spans independently derived by REA-R7.
#[test]
#[ignore = "requires explicit DAYZ_CHARACTERS_PBO"]
fn r7_selected_declared_oracle() {
    let package = ConfigPackage::from_bytes(
        std::fs::read(std::env::var_os("DAYZ_CHARACTERS_PBO").unwrap()).unwrap(),
    )
    .unwrap();
    let view = package.compiled_view();
    let limits = QueryLimits::default();
    let root = view.children_declared(&[b"CfgVehicles"], limits).unwrap();
    let expected: &[(&str, usize, usize, bool)] = &[
        ("AllVehicles", 1676, 1689, true),
        ("Man", 1689, 1698, false),
        ("SurvivorBase", 1698, 1716, false),
        ("SurvivorMale_Base", 1716, 1739, false),
        ("SurvivorFemale_Base", 1739, 1764, false),
        ("SurvivorM_Mirek", 1764, 1785, false),
        ("SurvivorM_Boris", 1785, 1806, false),
        ("SurvivorM_Cyril", 1806, 1827, false),
        ("SurvivorM_Denis", 1827, 1848, false),
        ("SurvivorM_Elias", 1848, 1869, false),
        ("SurvivorM_Francis", 1869, 1892, false),
        ("SurvivorM_Guo", 1892, 1911, false),
        ("SurvivorM_Hassan", 1911, 1933, false),
        ("SurvivorM_Indar", 1933, 1954, false),
        ("SurvivorM_Jose", 1954, 1974, false),
        ("SurvivorM_Kaito", 1974, 1995, false),
        ("SurvivorM_Lewis", 1995, 2016, false),
        ("SurvivorM_Manua", 2016, 2037, false),
        ("SurvivorM_Niki", 2037, 2057, false),
        ("SurvivorM_Oliver", 2057, 2079, false),
        ("SurvivorM_Peter", 2079, 2100, false),
        ("SurvivorM_Quinn", 2100, 2121, false),
        ("SurvivorM_Rolf", 2121, 2141, false),
        ("SurvivorM_Seth", 2141, 2161, false),
        ("SurvivorM_Taiki", 2161, 2182, false),
        ("SurvivorF_Eva", 2182, 2201, false),
        ("SurvivorF_Frida", 2201, 2222, false),
        ("SurvivorF_Gabi", 2222, 2242, false),
        ("SurvivorF_Helga", 2242, 2263, false),
        ("SurvivorF_Irena", 2263, 2284, false),
        ("SurvivorF_Judy", 2284, 2304, false),
        ("SurvivorF_Keiko", 2304, 2325, false),
        ("SurvivorF_Linda", 2325, 2346, false),
        ("SurvivorF_Maria", 2346, 2367, false),
        ("SurvivorF_Naomi", 2367, 2388, false),
        ("SurvivorF_Baty", 2388, 2408, false),
    ];
    assert_eq!(root.children.len(), expected.len());
    for (actual, (name, start, end, external)) in root.children.iter().zip(expected) {
        assert_eq!(actual.name.bytes, name.as_bytes());
        assert_eq!(actual.record_span, *start..*end);
        assert_eq!(actual.package_record_span, 1939 + *start..1939 + *end);
        assert_eq!(
            actual.kind,
            if *external {
                DeclaredChildKind::ExternalClass
            } else {
                DeclaredChildKind::Class
            }
        );
    }
    {
        let r = view
            .query_declared(
                &[
                    b"CfgVehicles",
                    "SurvivorMale_Base".as_bytes(),
                    b"Lifespan",
                    b"Beard",
                    b"mat",
                ],
                limits,
            )
            .unwrap();
        assert_eq!(r.value.record_span, 140952..141255);
        let DeclaredValue::StringArray(items) = r.value.value else {
            panic!("expected strings")
        };
        let expected: &[(&str, usize, usize)] = &[
            ("#(argb,8,8,3)color(0.15,0.15,0.15,1.0,CO)", 140959, 141001),
            (
                "dz\\characters\\heads\\data\\hhl_dummy_skin_material.rvmat",
                141002,
                141057,
            ),
            ("#(argb,8,8,3)color(0.15,0.15,0.15,1.0,CO)", 141058, 141100),
            (
                "dz\\characters\\heads\\data\\hhl_dummy_skin_material.rvmat",
                141101,
                141156,
            ),
            ("#(argb,8,8,3)color(0.15,0.15,0.15,1.0,CO)", 141157, 141199),
            (
                "dz\\characters\\heads\\data\\hhl_dummy_skin_material.rvmat",
                141200,
                141255,
            ),
        ];
        assert_eq!(items.len(), expected.len());
        for (item, (text, start, end)) in items.iter().zip(expected) {
            assert_eq!(item.bytes, text.as_bytes());
            assert_eq!(item.encoded_span, *start..*end);
        }
    }
    {
        let r = view
            .query_declared(
                &[
                    b"CfgVehicles",
                    "SurvivorM_Mirek".as_bytes(),
                    b"Lifespan",
                    b"Beard",
                    b"mat",
                ],
                limits,
            )
            .unwrap();
        assert_eq!(r.value.record_span, 142622..143122);
        let DeclaredValue::StringArray(items) = r.value.value else {
            panic!("expected strings")
        };
        let expected: &[(&str, usize, usize)] = &[
            (
                "dz\\characters\\heads\\data\\m_adam\\hhl_m_adam_body_shaved_co.paa",
                142629,
                142691,
            ),
            (
                "dz\\characters\\heads\\data\\m_adam\\hhl_m_adam_body_shaved.rvmat",
                142692,
                142753,
            ),
            (
                "dz\\characters\\heads\\data\\m_adam\\hhl_m_adam_body_unshaved_co.paa",
                142754,
                142818,
            ),
            (
                "dz\\characters\\heads\\data\\m_adam\\hhl_m_adam_body_unshaved.rvmat",
                142819,
                142882,
            ),
            (
                "dz\\characters\\heads\\data\\m_adam\\hhl_m_adam_body_bearded_co.paa",
                142883,
                142946,
            ),
            (
                "dz\\characters\\heads\\data\\m_adam\\hhl_m_adam_body_bearded.rvmat",
                142947,
                143009,
            ),
            (
                "dz\\characters\\heads\\data\\m_adam\\hhl_m_adam_beard_ca.paa",
                143010,
                143066,
            ),
            (
                "dz\\characters\\heads\\data\\m_adam\\hhl_m_adam_beard.rvmat",
                143067,
                143122,
            ),
        ];
        assert_eq!(items.len(), expected.len());
        for (item, (text, start, end)) in items.iter().zip(expected) {
            assert_eq!(item.bytes, text.as_bytes());
            assert_eq!(item.encoded_span, *start..*end);
        }
    }
}
