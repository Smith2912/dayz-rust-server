use super::*;

pub(super) struct Selector {
    pub name: &'static str,
    pub member: usize,
    pub hash: &'static str,
    pub declaration: (usize, usize),
    pub init: (usize, usize),
    pub registration: (usize, usize),
}

pub(super) const SELECTORS: [Selector; 20] = [
    Selector {
        name: "CraftLongTorch",
        member: 813,
        hash: "7adc4c9978977143cd02f85ec60d8b860b7ab9688b02e945e38d10f5decaa07f",
        declaration: (0, 42),
        init: (46, 3329),
        registration: (422, 457),
    },
    Selector {
        name: "SharpenBroom",
        member: 983,
        hash: "d9dc65501e758e795d07687b8235a68ac0f3174ef0ade0707b4cdf13acafec92",
        declaration: (0, 40),
        init: (44, 4928),
        registration: (461, 494),
    },
    Selector {
        name: "SharpenLongStick",
        member: 984,
        hash: "d5945c3d5672d1aa638529bc94c9c60526841ac4520a6c4115c26726d6e6b0af",
        declaration: (0, 44),
        init: (48, 3672),
        registration: (498, 535),
    },
    Selector {
        name: "PokeHolesBarrel",
        member: 948,
        hash: "e450fdd3a725a1caf889afb93bc82f6ef525a4b4509c0d97ddbbe56e8e81edcf",
        declaration: (0, 43),
        init: (47, 3833),
        registration: (539, 575),
    },
    Selector {
        name: "CraftBaseBallBatNailed",
        member: 776,
        hash: "cdf5629d8f5e60ae5d3d6cae8b3f892e916c89359ab5aa34ceb3e5cb00ddf331",
        declaration: (0, 50),
        init: (53, 2758),
        registration: (579, 622),
    },
    Selector {
        name: "CraftBaseBallBatBarbed",
        member: 775,
        hash: "731513a2800a621552c469922ed612f7fd2b4bff2a8e0876870074b0a57c96c4",
        declaration: (0, 50),
        init: (53, 2762),
        registration: (626, 669),
    },
    Selector {
        name: "CraftChristmasLightsHeadband",
        member: 784,
        hash: "214ffff21c056f117334b296c7d3bdbcfc6b6ec68be01ed47d057700948e92e1",
        declaration: (0, 56),
        init: (60, 3249),
        registration: (673, 722),
    },
    Selector {
        name: "CraftGhillieHood",
        member: 797,
        hash: "b1ec2cea99f661a12a9ef9859bd6a2baabf5d984e30600b3354ffec586e32455",
        declaration: (0, 44),
        init: (48, 3252),
        registration: (726, 763),
    },
    Selector {
        name: "DeCraftGhillieHood",
        member: 856,
        hash: "1acfccd83410a17e6f9c6581035dfd998e194e65bc226182de827a30e5862574",
        declaration: (0, 46),
        init: (50, 5783),
        registration: (767, 806),
    },
    Selector {
        name: "CraftGhillieAttachment",
        member: 795,
        hash: "e340e75b9135ec5e8d9bb32543e6f0e7375c0325db5806a9f2ec360f1a4906c2",
        declaration: (0, 50),
        init: (54, 3263),
        registration: (810, 853),
    },
    Selector {
        name: "DeCraftGhillieAttachment",
        member: 854,
        hash: "ed92e573058fa0da814d472cb4fc81d3850eb46a7c4ebe736429e6dc2375510c",
        declaration: (0, 52),
        init: (56, 5784),
        registration: (857, 902),
    },
    Selector {
        name: "CraftGhillieBushrag",
        member: 796,
        hash: "de101d88e52e052b6a8f529335ac8fa6fb0c1e1b0d5e45aa01be3c09d1a162cc",
        declaration: (0, 47),
        init: (51, 3260),
        registration: (906, 946),
    },
    Selector {
        name: "DeCraftGhillieBushrag",
        member: 855,
        hash: "dbbf43ec33b9e345baed4338e54bb6be9f9a6d946a67a8b17126a1047cf7fec7",
        declaration: (0, 49),
        init: (53, 5789),
        registration: (950, 992),
    },
    Selector {
        name: "CraftGhillieTop",
        member: 799,
        hash: "902f379d9f4ea1842375ba01176d7d05aed2ea1cd48a268022b8ff8e83cdad4f",
        declaration: (0, 43),
        init: (47, 3249),
        registration: (996, 1032),
    },
    Selector {
        name: "DeCraftGhillieTop",
        member: 858,
        hash: "df99d2a4dc1ffa6fa3a5b73299c07ec742f8a3e3b35310a938c248ae7fd84769",
        declaration: (0, 45),
        init: (49, 5781),
        registration: (1036, 1074),
    },
    Selector {
        name: "CraftGhillieSuit",
        member: 798,
        hash: "ca2079ba2b028b4543deefeb89eeef81affd06bcc86ac4657f6be316239c0c58",
        declaration: (0, 44),
        init: (48, 3254),
        registration: (1078, 1115),
    },
    Selector {
        name: "DeCraftGhillieSuit",
        member: 857,
        hash: "2b80bdc888c55e154950f7b445a5451a761ac07754e00bd0a4fb0d05ec45da32",
        declaration: (0, 46),
        init: (50, 5747),
        registration: (1119, 1158),
    },
    Selector {
        name: "CraftStoneKnife",
        member: 825,
        hash: "dbc8d9130e271440d06180528801ef70280a5a3633a29453193f1a0641e419db",
        declaration: (0, 43),
        init: (47, 3332),
        registration: (1162, 1198),
    },
    Selector {
        name: "CraftRagRope",
        member: 818,
        hash: "26441f06cdce8dbd348c55f49b1c35b564f001fdef25f1409c18647defbf4cf7",
        declaration: (0, 40),
        init: (44, 3222),
        registration: (1278, 1311),
    },
    Selector {
        name: "CraftSuppressor",
        member: 826,
        hash: "d2798cb15cede9fe8e53fd6034a9ebcba759fd482b4aef986c3508fb15d3fa55",
        declaration: (0, 43),
        init: (46, 3255),
        registration: (1315, 1351),
    },
];

pub(super) const ANIMATION_SELECTORS: [Selector; 21] = [
    Selector {
        name: "CleanWeapon",
        member: 766,
        hash: "fac08415f898290c7f97efb1804badf94014b5bebd056c7bedd531ab8eb5f985",
        declaration: (0, 33),
        init: (37, 1937),
        registration: (1355, 1387),
    },
    Selector {
        name: "RepairWithTape",
        member: 972,
        hash: "79b7ac1061ffef6d20e95082fba3de86122d8eb238cdbfe13dd9b66d301890ce",
        declaration: (0, 42),
        init: (46, 3587),
        registration: (1391, 1426),
    },
    Selector {
        name: "CraftBoneKnife",
        member: 780,
        hash: "336847d0850aeeedb2da3da10d279a55a648af0d6219bad89887d6868d711dc5",
        declaration: (0, 42),
        init: (46, 3336),
        registration: (1512, 1547),
    },
    Selector {
        name: "CraftBoneHook",
        member: 779,
        hash: "17ed3ffc7f5a0ba461cc1727ad455ff22123ca1fb56880855b5b0edf38c5c80c",
        declaration: (0, 41),
        init: (45, 4400),
        registration: (1629, 1663),
    },
    Selector {
        name: "CraftWoodenHook",
        member: 836,
        hash: "a31e3f69bc3d4deec361be652036a5b85983d1e3e349bbeedeabe3dfeccf9a8b",
        declaration: (0, 43),
        init: (47, 4170),
        registration: (1667, 1703),
    },
    Selector {
        name: "CraftBurlapStrips",
        member: 782,
        hash: "6d0815301c9c31c08c9b3f4433ebc8495356e46f9d65ad4b5be3c535d22d85ea",
        declaration: (0, 45),
        init: (49, 3998),
        registration: (1707, 1745),
    },
    Selector {
        name: "CraftLeatherCourierBag",
        member: 809,
        hash: "e5618053b2996cd7a1e52e8114ba158a5ad91aedff0a533552988e1f151aeabb",
        declaration: (0, 50),
        init: (54, 3349),
        registration: (1749, 1792),
    },
    Selector {
        name: "CraftCourierBag",
        member: 786,
        hash: "1244db3609ddf976ef81fba3170c725064e8ae525760ead36ad0bc8f1bbdb575",
        declaration: (0, 43),
        init: (46, 3331),
        registration: (1796, 1832),
    },
    Selector {
        name: "CraftImprovisedBag",
        member: 805,
        hash: "d2eb8d4dee91215a11489923f882713829a916e516ad41d1d6e97cb0ee46a492",
        declaration: (0, 46),
        init: (50, 3258),
        registration: (1836, 1875),
    },
    Selector {
        name: "CraftImprovisedLeatherBag",
        member: 807,
        hash: "bdf7e6a75429a867246273a13f00b3e29916cfe4c046f3d530338c76c927e4ef",
        declaration: (0, 53),
        init: (57, 3278),
        registration: (1879, 1925),
    },
    Selector {
        name: "CraftImprovisedExplosive",
        member: 806,
        hash: "5f99869a01ef304de199f855adb9593659f649a1859e02973363ca23a381a217",
        declaration: (0, 52),
        init: (56, 3321),
        registration: (1929, 1974),
    },
    Selector {
        name: "CraftLeatherSack",
        member: 811,
        hash: "db042dcf2a644f66ab5380ad1a860877f010f47dffff23f612de035dab292ca4",
        declaration: (0, 44),
        init: (47, 3285),
        registration: (1978, 2015),
    },
    Selector {
        name: "CraftLeatherBelt",
        member: 808,
        hash: "d5f266987220844319a35c388c2aa011d4410e86a556c74787e7b5d3286650b4",
        declaration: (0, 44),
        init: (47, 3281),
        registration: (2019, 2056),
    },
    Selector {
        name: "CraftLeatherSheath",
        member: 812,
        hash: "559eb15ada014b82c544fa15a9fefbc45f30a946df9bd8b0406cd1de1bc81dfb",
        declaration: (0, 46),
        init: (49, 3284),
        registration: (2060, 2099),
    },
    Selector {
        name: "CraftLeatherHippack",
        member: 810,
        hash: "a20451bea1646054b301341c4b89c95ee4e6506cd27616698f5e6f37cc5be143",
        declaration: (0, 47),
        init: (50, 3290),
        registration: (2103, 2143),
    },
    Selector {
        name: "CraftFoxHeaddress",
        member: 793,
        hash: "26e6845c8b3a479e5030ccd4d8c44ce482d90d424e269a3e5a2ab655447bca4e",
        declaration: (0, 45),
        init: (48, 3272),
        registration: (2147, 2185),
    },
    Selector {
        name: "DeCraftLeatherCourierBag",
        member: 864,
        hash: "1655dffadefb734de2d8fb0c9bbc4dd121def8f0ec360d803a742c3657a3c893",
        declaration: (0, 52),
        init: (56, 5776),
        registration: (2189, 2234),
    },
    Selector {
        name: "DeCraftCourierBag",
        member: 850,
        hash: "474f01a757e13cc69e400f2a8e556c81c249be882345dcd502eb91a9550267ed",
        declaration: (0, 45),
        init: (49, 5765),
        registration: (2238, 2276),
    },
    Selector {
        name: "DeCraftImprovisedBag",
        member: 862,
        hash: "63f036529f0bf4941e564d16fa5b04d6fc98bcff3c523167dd07ef26c151cc4f",
        declaration: (0, 48),
        init: (52, 5777),
        registration: (2280, 2321),
    },
    Selector {
        name: "DeCraftImprovisedLeatherBag",
        member: 863,
        hash: "c45031b8161633d25c9a707bec557ec015d18c87d90125636cea31926dfc5eeb",
        declaration: (0, 55),
        init: (59, 5788),
        registration: (2325, 2373),
    },
    Selector {
        name: "DeCraftLeatherSack",
        member: 865,
        hash: "425a2cb6a399048bee42eaba52984461a906c6fcc51abeb79d1644e019c24507",
        declaration: (0, 46),
        init: (50, 4418),
        registration: (2377, 2416),
    },
];

struct Reader<'a> {
    bytes: &'a [u8],
    tokens: Vec<crate::Token>,
    at: usize,
}
impl<'a> Reader<'a> {
    fn new(
        bytes: &'a [u8],
        limits: &BatchLimits,
        usage: &mut BatchUsage,
    ) -> Result<Self, BatchError> {
        let tokens = crate::tokenize(bytes).map_err(|_| BatchError::Unsupported)?;
        let count = tokens.len();
        usage.tokens = usage
            .tokens
            .checked_add(count)
            .ok_or(BatchError::Capacity)?;
        usage.max_body_tokens = usage.max_body_tokens.max(count);
        if count > limits.max_tokens_per_body || usage.tokens > limits.max_tokens {
            return Err(BatchError::Capacity);
        }
        let mut end = 0;
        for t in &tokens {
            if t.span.start != end || t.span.end <= end {
                return Err(BatchError::Unsupported);
            }
            end = t.span.end;
        }
        if end != bytes.len() {
            return Err(BatchError::Unsupported);
        }
        Ok(Self {
            bytes,
            tokens,
            at: 0,
        })
    }
    fn next(&mut self) -> Option<(crate::Kind, &'a [u8])> {
        while let Some(t) = self.tokens.get(self.at) {
            self.at += 1;
            if matches!(
                t.kind,
                crate::Kind::Space
                    | crate::Kind::Newline
                    | crate::Kind::LineComment
                    | crate::Kind::BlockComment
            ) {
                continue;
            }
            return Some((t.kind, &self.bytes[t.span.clone()]));
        }
        None
    }
    fn expect(&mut self, text: &[u8]) -> Result<(), BatchError> {
        if self.next().is_some_and(|(_, b)| b == text) {
            Ok(())
        } else {
            Err(BatchError::Unsupported)
        }
    }
    fn value(&mut self) -> Result<Value<'a>, BatchError> {
        let (kind, mut b) = self.next().ok_or(BatchError::Unsupported)?;
        let mut negative = false;
        if b == b"-" || b == b"+" {
            negative = b == b"-";
            let n = self.next().ok_or(BatchError::Unsupported)?;
            if n.0 != crate::Kind::Number {
                return Err(BatchError::Unsupported);
            }
            b = n.1;
        } else if kind == crate::Kind::Identifier {
            return match b {
                b"true" => Ok(Value::Bool(true)),
                b"false" => Ok(Value::Bool(false)),
                _ => Err(BatchError::Unsupported),
            };
        } else if kind == crate::Kind::DoubleQuoted {
            if b.len() < 2 || b[1..b.len() - 1].contains(&b'\\') {
                return Err(BatchError::Unsupported);
            }
            return Ok(Value::Text(
                std::str::from_utf8(&b[1..b.len() - 1]).map_err(|_| BatchError::Unsupported)?,
            ));
        } else if kind != crate::Kind::Number {
            return Err(BatchError::Unsupported);
        }
        if b.is_empty()
            || !b.iter().all(|x| x.is_ascii_digit() || *x == b'.')
            || b.iter().filter(|x| **x == b'.').count() > 1
        {
            return Err(BatchError::Unsupported);
        }
        let s = std::str::from_utf8(b).map_err(|_| BatchError::Unsupported)?;
        Ok(Value::Number(s, negative))
    }
    fn index(&mut self) -> Result<usize, BatchError> {
        match self.value()? {
            Value::Number(n, false) if !n.contains('.') => {
                n.parse().map_err(|_| BatchError::Unsupported)
            }
            _ => Err(BatchError::Unsupported),
        }
    }
}
enum Value<'a> {
    Text(&'a str),
    Bool(bool),
    Number(&'a str, bool),
}
impl Value<'_> {
    fn integer(&self) -> Result<i32, BatchError> {
        match self {
            Self::Bool(false) => Ok(0),
            Self::Number(n, neg) if !n.contains('.') => {
                let x: i64 = n.parse().map_err(|_| BatchError::Unsupported)?;
                i32::try_from(if *neg { -x } else { x }).map_err(|_| BatchError::Unsupported)
            }
            _ => Err(BatchError::Unsupported),
        }
    }
    fn boolean(&self) -> Result<bool, BatchError> {
        match self {
            Self::Bool(v) => Ok(*v),
            Self::Number("0", false) => Ok(false),
            Self::Number("1", false) => Ok(true),
            _ => Err(BatchError::Unsupported),
        }
    }
    fn float(&self) -> Result<f32, BatchError> {
        match self {
            Self::Number(n, neg) => {
                let mut v: f32 = n.parse().map_err(|_| BatchError::Unsupported)?;
                if *neg {
                    v = -v;
                }
                if v.is_finite() {
                    Ok(v)
                } else {
                    Err(BatchError::Unsupported)
                }
            }
            _ => Err(BatchError::Unsupported),
        }
    }
    fn text(&self) -> Result<&str, BatchError> {
        if let Self::Text(s) = self {
            Ok(s)
        } else {
            Err(BatchError::Unsupported)
        }
    }
}
fn charge(usage: &mut BatchUsage, limit: usize, n: usize) -> Result<(), BatchError> {
    usage.string_bytes = usage
        .string_bytes
        .checked_add(n)
        .ok_or(BatchError::Capacity)?;
    if usage.string_bytes > limit {
        return Err(BatchError::Capacity);
    }
    Ok(())
}
fn apply(
    recipe: &mut RecipeState,
    field: &[u8],
    index: Option<usize>,
    v: Value<'_>,
    usage: &mut BatchUsage,
    limits: &BatchLimits,
) -> Result<(), BatchError> {
    match (field, index) {
        (b"m_Name", None) => {
            let s = v.text()?;
            charge(usage, limits.max_string_bytes, s.len())?;
            recipe.name = s.into();
        }
        (b"m_IsInstaRecipe", None) => recipe.instant = Slot::Value(v.boolean()?),
        (b"m_AnimationLength", None) => recipe.animation_length = v.float()?,
        (b"m_Specialty", None) => recipe.specialty = v.float()?,
        (f, Some(i))
            if i < 2
                && matches!(
                    f,
                    b"m_MinDamageIngredient"
                        | b"m_MaxDamageIngredient"
                        | b"m_MinQuantityIngredient"
                        | b"m_MaxQuantityIngredient"
                        | b"m_IngredientAddHealth"
                        | b"m_IngredientSetHealth"
                        | b"m_IngredientAddQuantity"
                ) =>
        {
            let x = &mut recipe.ingredients[i];
            let v = Slot::Value(v.float()?);
            match f {
                b"m_MinDamageIngredient" => x.min_damage = v,
                b"m_MaxDamageIngredient" => x.max_damage = v,
                b"m_MinQuantityIngredient" => x.min_quantity = v,
                b"m_MaxQuantityIngredient" => x.max_quantity = v,
                b"m_IngredientAddHealth" => x.add_health = v,
                b"m_IngredientSetHealth" => x.set_health = v,
                _ => x.add_quantity = v,
            }
        }
        (f, Some(i))
            if i < 2 && matches!(f, b"m_IngredientDestroy" | b"m_IngredientUseSoftSkills") =>
        {
            let x = &mut recipe.ingredients[i];
            let v = Slot::Value(v.boolean()?);
            if f == b"m_IngredientDestroy" {
                x.destroy = v;
            } else {
                x.use_soft_skills = v;
            }
        }
        (f, Some(i)) if i < 10 && matches!(f, b"m_ResultSetQuantity" | b"m_ResultSetHealth") => {
            let x = &mut recipe.results[i];
            let v = Slot::Value(v.float()?);
            if f == b"m_ResultSetQuantity" {
                x.set_quantity = v;
            } else {
                x.set_health = v;
            }
        }
        (f, Some(i))
            if i < 10 && matches!(f, b"m_ResultSetFullQuantity" | b"m_ResultUseSoftSkills") =>
        {
            let x = &mut recipe.results[i];
            let v = Slot::Value(v.boolean()?);
            if f == b"m_ResultSetFullQuantity" {
                x.set_full_quantity = v;
            } else {
                x.use_soft_skills = v;
            }
        }
        (f, Some(i))
            if i < 10
                && matches!(
                    f,
                    b"m_ResultInheritsHealth"
                        | b"m_ResultInheritsColor"
                        | b"m_ResultToInventory"
                        | b"m_ResultReplacesIngredient"
                ) =>
        {
            let x = &mut recipe.results[i];
            let v = Slot::Value(v.integer()?);
            match f {
                b"m_ResultInheritsHealth" => x.inherits_health = v,
                b"m_ResultInheritsColor" => x.inherits_color = v,
                b"m_ResultToInventory" => x.to_inventory = v,
                _ => x.replaces_ingredient = v,
            }
        }
        _ => return Err(BatchError::Unsupported),
    }
    Ok(())
}
pub(super) fn parse(
    bytes: &[u8],
    selector: &Selector,
    limits: &BatchLimits,
    usage: &mut BatchUsage,
) -> Result<(RecipeState, Vec<HelperEvent>), BatchError> {
    parse_impl(bytes, (selector.name, selector.member, selector.declaration.1), limits, usage, None)
}
#[derive(Default)]
pub(super) struct MetadataUsage {
    pub objects: usize,
    pub max_per_recipe: usize,
    pub writes: usize,
    pub inserts: usize,
}
pub(super) fn parse_animated(
    bytes: &[u8],
    selector: &Selector,
    limits: &AnimationBatchLimits,
    usage: &mut BatchUsage,
    metadata: &mut MetadataUsage,
    ids: [i32; 2],
) -> Result<(RecipeState, Vec<HelperEvent>), BatchError> {
    parse_impl(
        bytes,
        (selector.name, selector.member, selector.declaration.1),
        &limits.batch,
        usage,
        Some((limits, metadata, ids)),
    )
}
/// Read an isolated Init body without publishing or mutating plugin registration state.
pub(crate) fn read_literal_init(bytes: &[u8], name: &str) -> Option<RecipeState> {
    let limits = AnimationBatchLimits::default();
    let (recipe, _) = parse_impl(
        bytes,
        (name, 0, 0),
        &limits.batch,
        &mut BatchUsage::default(),
        Some((&limits, &mut MetadataUsage::default(), [1, 2])),
    ).ok()?;
    Some(recipe)
}

fn parse_impl(
    bytes: &[u8],
    (name, member, end): (&str, usize, usize),
    limits: &BatchLimits,
    usage: &mut BatchUsage,
    mut animation: Option<(&AnimationBatchLimits, &mut MetadataUsage, [i32; 2])>,
) -> Result<(RecipeState, Vec<HelperEvent>), BatchError> {
    let mut r = Reader::new(bytes, limits, usage)?;
    r.expect(b"override")?;
    r.expect(b"void")?;
    r.expect(b"Init")?;
    r.expect(b"(")?;
    r.expect(b")")?;
    r.expect(b"{")?;
    charge(
        usage,
        limits.max_string_bytes,
        name.len() + "RecipeBase default name".len(),
    )?;
    let mut recipe = RecipeState::base(name, member, end);
    let mut events = Vec::new();
    loop {
        let (kind, token) = r.next().ok_or(BatchError::Unsupported)?;
        if token == b"}" {
            break;
        }
        if kind != crate::Kind::Identifier {
            return Err(BatchError::Unsupported);
        }
        usage.operations = usage
            .operations
            .checked_add(1)
            .ok_or(BatchError::Capacity)?;
        if usage.operations > limits.max_operations {
            return Err(BatchError::Capacity);
        }
        if token == b"InsertIngredient" {
            r.expect(b"(")?;
            let i = r.index()?;
            if i >= 2 {
                return Err(BatchError::Unsupported);
            }
            r.expect(b",")?;
            let v = r.value()?;
            let name = v.text()?;
            let next = r.next().ok_or(BatchError::Unsupported)?;
            if next.1 == b")" {
                r.expect(b";")?;
                charge(
                    usage,
                    limits.max_string_bytes,
                    name.len().checked_mul(2).ok_or(BatchError::Capacity)?,
                )?;
                recipe.insert_ingredient(i, name, &mut events);
            } else if next.1 == b"," {
                let (metadata_limits, counts, ids) =
                    animation.as_mut().ok_or(BatchError::Unsupported)?;
                r.expect(b"DayZPlayerConstants")?;
                r.expect(b".")?;
                let sym = r.next().ok_or(BatchError::Unsupported)?;
                let uid = match sym.1 {
                    b"CMD_ACTIONFB_CLEANING_WEAPON" => ids[0],
                    b"CMD_ACTIONFB_PATCHING_DUCTTAPE" => ids[1],
                    _ => return Err(BatchError::Unsupported),
                };
                r.expect(b",")?;
                let visible = match r.value()? {
                    Value::Bool(x) => x,
                    _ => return Err(BatchError::Unsupported),
                };
                r.expect(b")")?;
                r.expect(b";")?;
                if !recipe.animation_infos.is_empty() || uid == recipe.uid {
                    return Err(BatchError::Unsupported);
                }
                let objects = counts.objects.checked_add(1).ok_or(BatchError::Capacity)?;
                let writes = counts.writes.checked_add(3).ok_or(BatchError::Capacity)?;
                let inserts = counts.inserts.checked_add(1).ok_or(BatchError::Capacity)?;
                if objects > metadata_limits.max_metadata_objects
                    || metadata_limits.max_metadata_per_recipe < 1
                    || writes > metadata_limits.max_metadata_constructor_writes
                    || inserts > metadata_limits.max_insert_at_calls
                {
                    return Err(BatchError::Capacity);
                }
                charge(
                    usage,
                    limits.max_string_bytes,
                    name.len().checked_mul(3).ok_or(BatchError::Capacity)?,
                )?;
                recipe.ingredients[i].alternatives.push(name.into());
                recipe.ingredients[i].sound_categories.push(String::new());
                events.push(HelperEvent::InsertIngredient {
                    index: i,
                    name: name.into(),
                    sound_category: String::new(),
                    uid,
                    show_item: visible,
                });
                let metadata = AnimationInfo {
                    ingredient: name.into(),
                    animation_id: uid,
                    item_visible: visible,
                };
                recipe.animation_infos.insert(0, metadata);
                counts.objects = objects;
                counts.max_per_recipe = counts.max_per_recipe.max(1);
                counts.writes = writes;
                counts.inserts = inserts;
            } else {
                return Err(BatchError::Unsupported);
            }
        } else if token == b"InsertIngredientEx" {
            if animation.is_none() {
                return Err(BatchError::Unsupported);
            }
            r.expect(b"(")?;
            let i = r.index()?;
            if i >= 2 {
                return Err(BatchError::Unsupported);
            }
            r.expect(b",")?;
            let v = r.value()?;
            let name = v.text()?;
            r.expect(b",")?;
            let v = r.value()?;
            let sound = v.text()?;
            r.expect(b")")?;
            r.expect(b";")?;
            let size = name
                .len()
                .checked_add(sound.len())
                .and_then(|n| n.checked_mul(2))
                .ok_or(BatchError::Capacity)?;
            charge(usage, limits.max_string_bytes, size)?;
            recipe.insert_ingredient_ex(i, name, sound, &mut events);
        } else if token == b"AddResult" {
            r.expect(b"(")?;
            let v = r.value()?;
            let s = v.text()?;
            r.expect(b")")?;
            r.expect(b";")?;
            if recipe.number_of_results >= 10 {
                return Err(BatchError::Unsupported);
            }
            charge(
                usage,
                limits.max_string_bytes,
                s.len().checked_mul(2).ok_or(BatchError::Capacity)?,
            )?;
            recipe.add_result(s, &mut events);
        } else {
            let next = r.next().ok_or(BatchError::Unsupported)?;
            let index = if next.1 == b"[" {
                let i = r.index()?;
                r.expect(b"]")?;
                r.expect(b"=")?;
                Some(i)
            } else if next.1 == b"=" {
                None
            } else {
                return Err(BatchError::Unsupported);
            };
            let v = r.value()?;
            r.expect(b";")?;
            apply(&mut recipe, token, index, v, usage, limits)?;
        }
    }
    if r.next().is_some() {
        return Err(BatchError::Unsupported);
    }
    Ok((recipe, events))
}

pub(super) fn parse_split(
    bytes: &[u8],
    limits: &BatchLimits,
    usage: &mut BatchUsage,
    uid: i32,
) -> Result<(RecipeState, Vec<HelperEvent>, HelperEvent, AnimationInfo), BatchError> {
    let selector = Selector {
        name: "SplitLongWoodenStick",
        member: 989,
        hash: "",
        declaration: (0, 48),
        init: (48, 1755),
        registration: (2420, 2461),
    };
    let mut r = Reader::new(bytes, limits, usage)?;
    r.expect(b"override")?;
    r.expect(b"void")?;
    r.expect(b"Init")?;
    r.expect(b"(")?;
    r.expect(b")")?;
    r.expect(b"{")?;
    charge(
        usage,
        limits.max_string_bytes,
        selector.name.len() + "RecipeBase default name".len(),
    )?;
    let mut recipe = RecipeState::base(selector.name, selector.member, selector.declaration.1);
    let mut completed = Vec::new();
    loop {
        let (kind, token) = r.next().ok_or(BatchError::Unsupported)?;
        if kind != crate::Kind::Identifier {
            return Err(BatchError::Unsupported);
        }
        usage.operations = usage
            .operations
            .checked_add(1)
            .ok_or(BatchError::Capacity)?;
        if usage.operations > limits.max_operations {
            return Err(BatchError::Capacity);
        }
        if token == b"InsertIngredient" {
            r.expect(b"(")?;
            let i = r.index()?;
            if i >= 2 {
                return Err(BatchError::Unsupported);
            };
            r.expect(b",")?;
            let val = r.value()?;
            let name = val.text()?;
            let next = r.next().ok_or(BatchError::Unsupported)?;
            if next.1 == b")" {
                r.expect(b";")?;
                charge(
                    usage,
                    limits.max_string_bytes,
                    name.len().checked_mul(2).ok_or(BatchError::Capacity)?,
                )?;
                recipe.insert_ingredient(i, name, &mut completed);
            } else if next.1 == b"," {
                r.expect(b"DayZPlayerConstants")?;
                r.expect(b".")?;
                r.expect(b"CMD_ACTIONFB_SPLITTING_FIREWOOD")?;
                r.expect(b",")?;
                let visible = match r.value()? {
                    Value::Bool(b) => b,
                    _ => return Err(BatchError::Unsupported),
                };
                r.expect(b")")?;
                r.expect(b";")?;
                if uid == recipe.uid {
                    return Err(BatchError::Unsupported);
                }
                charge(
                    usage,
                    limits.max_string_bytes,
                    name.len().checked_mul(3).ok_or(BatchError::Capacity)?,
                )?;
                recipe.ingredients[i].alternatives.push(name.into());
                recipe.ingredients[i].sound_categories.push(String::new());
                let event = HelperEvent::InsertIngredient {
                    index: i,
                    name: name.into(),
                    sound_category: String::new(),
                    uid,
                    show_item: visible,
                };
                let info = AnimationInfo {
                    ingredient: name.into(),
                    animation_id: uid,
                    item_visible: visible,
                };
                if recipe.animation_infos.is_empty() {
                    recipe.animation_infos.insert(0, info);
                    completed.push(event);
                } else if recipe.animation_infos.len() == 1 && i == 1 && r.next().is_none() {
                    if usage.operations != 21 || completed.len() != 3 {
                        return Err(BatchError::Unsupported);
                    }
                    return Ok((recipe, completed, event, info));
                } else {
                    return Err(BatchError::Unsupported);
                }
            } else {
                return Err(BatchError::Unsupported);
            }
        } else {
            let next = r.next().ok_or(BatchError::Unsupported)?;
            let index = if next.1 == b"[" {
                let i = r.index()?;
                r.expect(b"]")?;
                r.expect(b"=")?;
                Some(i)
            } else if next.1 == b"=" {
                None
            } else {
                return Err(BatchError::Unsupported);
            };
            let value = r.value()?;
            r.expect(b";")?;
            apply(&mut recipe, token, index, value, usage, limits)?;
        }
    }
}
