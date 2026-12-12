use dayz_config::{
    ConfigPackage, DeclaredChildKind, DeclaredValue, QueryErrorKind, QueryLimits, SourceKind,
};

#[test]
#[ignore = "requires explicit DAYZ_CULTIVATION_PBO"]
fn pinned_addon_declared_horticulture_order_and_text() {
    let bytes = std::fs::read(std::env::var_os("DAYZ_CULTIVATION_PBO").unwrap()).unwrap();
    let package = ConfigPackage::from_bytes(bytes).unwrap();
    assert_eq!(package.identity().kind, SourceKind::Cultivation);
    assert_eq!(package.identity().member_index, 6);
    assert_eq!(package.identity().member_span, 43004..70030);
    let view = package.compiled_view();
    let limits = QueryLimits::default();
    let root = view
        .children_declared(&[b"CfgHorticulture"], limits)
        .unwrap();
    assert_eq!(root.children.len(), 1);
    assert_eq!(root.children[0].name.bytes, b"Plants");
    assert_eq!(root.children[0].kind, DeclaredChildKind::Class);
    let plants = view
        .children_declared(&[b"CfgHorticulture", b"Plants"], limits)
        .unwrap();
    let names: Vec<_> = plants.children.iter().map(|c| c.name.bytes).collect();
    assert_eq!(
        names,
        vec![
            b"Plant_Pepper".as_slice(),
            b"Plant_Tomato",
            b"Plant_Zucchini",
            b"Plant_Potato",
            b"Plant_Pumpkin",
            b"Plant_Cannabis"
        ]
    );
    for plant in names {
        let vars = view
            .children_declared(&[b"CfgHorticulture", b"Plants", plant], limits)
            .unwrap();
        assert_eq!(
            vars.children
                .iter()
                .map(|c| c.name.bytes)
                .collect::<Vec<_>>(),
            vec![
                b"infestedTex".as_slice(),
                b"infestedMat",
                b"healthyTex",
                b"healthyMat"
            ]
        );
        for child in vars.children {
            assert_eq!(child.kind, DeclaredChildKind::String);
            let value = view
                .query_declared(
                    &[b"CfgHorticulture", b"Plants", plant, child.name.bytes],
                    limits,
                )
                .unwrap();
            assert!(matches!(value.value.value, DeclaredValue::StringBytes(_)));
            assert_eq!(value.value.record_span, child.record_span);
            assert_eq!(value.value.package_record_span, child.package_record_span);
        }
    }
    let empty = view
        .query_declared(
            &[
                b"CfgHorticulture",
                b"Plants",
                b"Plant_Pepper",
                b"infestedMat",
            ],
            limits,
        )
        .unwrap();
    assert_eq!(empty.value.value, DeclaredValue::StringBytes(b""));
    assert_eq!(
        view.children_declared(&[b"CfgHorticulture", b"missing"], limits)
            .unwrap_err()
            .kind,
        QueryErrorKind::NotFoundDeclared
    );
}
