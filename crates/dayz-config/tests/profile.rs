use dayz_config::{
    ConfigPackage, DeclaredChildKind, DeclaredValue, SourceKind,
    profile::{DeclaredProfile, ProfileError, ProfileLimits},
};

fn package(key: &str) -> ConfigPackage {
    ConfigPackage::from_bytes(std::fs::read(std::env::var_os(key).unwrap()).unwrap()).unwrap()
}

#[test]
#[ignore = "requires DAYZ_CHARACTERS_PBO and DAYZ_DZ_PBO"]
fn all_local_roots_resolve_and_inherited_values_keep_provenance() {
    let characters = package("DAYZ_CHARACTERS_PBO");
    let dz = package("DAYZ_DZ_PBO");
    let profile = DeclaredProfile::new(&characters, &dz, ProfileLimits::default()).unwrap();
    assert!(std::ptr::eq(profile.package(SourceKind::Dz).unwrap(), &dz));
    assert!(std::ptr::eq(
        profile.package(SourceKind::Characters).unwrap(),
        &characters
    ));
    assert!(profile.package(SourceKind::Bin).is_none());
    let root = profile.root().unwrap();
    assert_eq!(root.children.len(), 36);
    assert_eq!(root.children[0].kind, DeclaredChildKind::ExternalClass);
    for child in &root.children {
        let chain = profile
            .ancestry(child.name.bytes)
            .unwrap_or_else(|e| panic!("{}: {e:?}", String::from_utf8_lossy(child.name.bytes)));
        assert_eq!(chain.last().unwrap().declaration.name.bytes, b"All");
        assert_eq!(chain.last().unwrap().source, SourceKind::Dz);
        assert!(
            matches!(&chain.last().unwrap().declaration.value, DeclaredValue::ClassRef(class) if class.inheritance.bytes.is_empty())
        );
        assert_eq!(chain[0].declaration.name.bytes, child.name.bytes);
    }
    let chain = profile.ancestry(b"SurvivorM_Mirek").unwrap();
    assert_eq!(
        chain
            .iter()
            .map(|w| w.declaration.name.bytes)
            .collect::<Vec<_>>(),
        vec![
            b"SurvivorM_Mirek".as_slice(),
            b"SurvivorMale_Base",
            b"SurvivorBase",
            b"Man",
            b"AllVehicles",
            b"All"
        ]
    );
    let binding = chain
        .iter()
        .find(|w| w.declaration.name.bytes == b"AllVehicles")
        .unwrap()
        .external_binding
        .as_ref()
        .unwrap();
    assert_eq!(binding.kind, DeclaredChildKind::ExternalClass);
    assert_eq!(binding.record_span, 1676..1689);
    assert_eq!(binding.package_record_span, 3615..3628);
    let ht = profile
        .lookup_inherited(b"SurvivorM_Mirek", b"htMin")
        .unwrap();
    assert_eq!(ht.source, SourceKind::Characters);
    assert_eq!(ht.defining_class, b"SurvivorBase");
    assert_eq!(ht.value.value, DeclaredValue::I32(60));
    assert_eq!(ht.value.record_span, 3622..3634);
    let base_ht = profile.lookup_inherited(b"AllVehicles", b"htMin").unwrap();
    assert_eq!(base_ht.source, SourceKind::Dz);
    assert_eq!(base_ht.defining_class, b"AllVehicles");
    assert_eq!(base_ht.value.value, DeclaredValue::I32(60));
    assert_eq!(base_ht.value.record_span, 53631..53643);
    let author = profile
        .lookup_inherited(b"SurvivorM_Mirek", b"author")
        .unwrap();
    assert_eq!(author.source, SourceKind::Dz);
    assert_eq!(author.defining_class, b"All");
    assert_eq!(author.value.value, DeclaredValue::StringBytes(b"dayz"));
    let children = profile.children_inherited(b"SurvivorM_Mirek").unwrap();
    let direct = characters
        .compiled_view()
        .children_declared(&[b"CfgVehicles", b"SurvivorM_Mirek"], Default::default())
        .unwrap();
    assert_eq!(
        children
            .iter()
            .take(direct.children.len())
            .map(|x| x.child.name.bytes)
            .collect::<Vec<_>>(),
        direct
            .children
            .iter()
            .map(|x| x.name.bytes)
            .collect::<Vec<_>>()
    );
    for (i, child) in children.iter().enumerate() {
        assert!(
            !children[..i]
                .iter()
                .any(|other| other.child.name.bytes == child.child.name.bytes)
        );
    }
    let inherited_ht = children
        .iter()
        .find(|child| child.child.name.bytes == b"htMin")
        .unwrap();
    assert_eq!(inherited_ht.source, SourceKind::Characters);
    assert_eq!(inherited_ht.defining_class, b"SurvivorBase");
    let lifespan = profile
        .lookup_inherited(b"SurvivorM_Mirek", b"Lifespan")
        .unwrap();
    assert_eq!(lifespan.defining_class, b"SurvivorM_Mirek");
    assert_eq!(lifespan.source, SourceKind::Characters);
    assert_eq!(lifespan.value.record_span, 142399..142413);
    let beard = profile
        .query_nested(b"SurvivorM_Mirek", &[b"Lifespan", b"Beard", b"mat"])
        .unwrap();
    assert_eq!(beard.source, SourceKind::Characters);
    assert_eq!(beard.defining_class, b"SurvivorM_Mirek");
    assert_eq!(beard.value.record_span, 142622..143122);
    assert!(matches!(beard.value.value, DeclaredValue::StringArray(ref v) if v.len() == 8));
    let bloody = profile
        .children_nested(b"SurvivorM_Mirek", &[b"BloodyHands"])
        .unwrap();
    assert_eq!(
        bloody
            .children
            .children
            .iter()
            .map(|x| x.name.bytes)
            .collect::<Vec<_>>(),
        vec![b"mat_normal".as_slice(), b"mat_blood"]
    );
    let text = profile
        .query_nested(b"SurvivorM_Mirek", &[b"BloodyHands", b"mat_blood"])
        .unwrap();
    assert_eq!(text.value.value_span, 142533..142599);
    assert!(matches!(
        profile.children_nested(b"SurvivorM_Mirek", &[]),
        Err(ProfileError::InvalidPath)
    ));
    assert!(matches!(
        profile.query_nested(b"SurvivorM_Mirek", &[b"htMin", b"x"]),
        Err(ProfileError::WrongKind)
    ));
    assert!(matches!(
        profile.query_nested(b"SurvivorM_Mirek", &[b"Lifespan", b"Beard", b"missing"]),
        Err(ProfileError::Query(e)) if e.kind == dayz_config::QueryErrorKind::NotFoundDeclared
    ));
    assert!(matches!(
        profile.ancestry(b"Missing"),
        Err(ProfileError::Missing)
    ));
    assert!(matches!(
        profile.lookup_inherited(b"SurvivorM_Mirek", b"MissingField"),
        Err(ProfileError::Missing)
    ));
    assert!(matches!(
        DeclaredProfile::new(&dz, &characters, ProfileLimits::default()),
        Err(ProfileError::WrongSource)
    ));
    for limits in [
        ProfileLimits {
            max_depth: 1,
            ..ProfileLimits::default()
        },
        ProfileLimits {
            max_queries: 1,
            ..ProfileLimits::default()
        },
        ProfileLimits {
            max_scan_bytes: 1,
            ..ProfileLimits::default()
        },
        ProfileLimits {
            max_memory_bytes: 1,
            ..ProfileLimits::default()
        },
        ProfileLimits {
            max_entries: 1,
            ..ProfileLimits::default()
        },
    ] {
        let limited = DeclaredProfile::new(&characters, &dz, limits).unwrap();
        assert!(matches!(
            limited.ancestry(b"SurvivorM_Mirek"),
            Err(ProfileError::Resource)
        ));
    }
    let limited = DeclaredProfile::new(
        &characters,
        &dz,
        ProfileLimits {
            max_children: 1,
            ..ProfileLimits::default()
        },
    )
    .unwrap();
    assert!(matches!(
        limited.children_inherited(b"SurvivorM_Mirek"),
        Err(ProfileError::Resource)
    ));
    assert!(matches!(
        limited.children_nested(b"SurvivorM_Mirek", &[b"BloodyHands"]),
        Err(ProfileError::Resource)
    ));
    let limited = DeclaredProfile::new(
        &characters,
        &dz,
        ProfileLimits {
            max_queries: 8,
            ..ProfileLimits::default()
        },
    )
    .unwrap();
    assert!(matches!(
        limited.query_nested(b"SurvivorM_Mirek", &[b"Lifespan", b"Beard", b"mat"]),
        Err(ProfileError::Resource)
    ));
}
