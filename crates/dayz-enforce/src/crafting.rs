use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct CraftingRecipe {
    pub id: i32,
    pub name: &'static str,
    pub input_a_tokens: &'static [&'static str],
    pub input_b_tokens: &'static [&'static str],
    pub consume_a_qty: f32,
    pub damage_a_hp: f32,
    pub consume_b_qty: f32,
    pub damage_b_hp: f32,
    pub output_classname: &'static str,
    pub output_count: u16,
    pub output_quantity: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CraftIngredientInput {
    pub classname: String,
    pub quantity: Option<f32>,
    pub health_hp: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CraftExecutionOutcome {
    pub recipe_id: i32,
    pub recipe_name: String,
    pub output_classname: String,
    pub output_count: u16,
    pub output_quantity: Option<f32>,
    pub consume_a_qty: f32,
    pub consume_all_a: bool,
    pub damage_a_hp: f32,
    pub consume_b_qty: f32,
    pub consume_all_b: bool,
    pub damage_b_hp: f32,
}

mod catalog;
pub use catalog::RecipeCatalog;

const KNIFE_OR_BLADE_TOKENS: &[&str] = &[
    "sickle",
    "hacksaw",
    "handsaw",
    "kitchenknife",
    "steakknife",
    "hayhook",
    "stoneknife",
    "cleaver",
    "combatknife",
    "jambiya",
    "huntingknife",
    "kukriknife",
    "kukri",
    "fangeknife",
    "machete",
    "crudemachete",
    "orientalmachete",
    "screwdriver",
    "crowbar",
    "pickaxe",
    "woodaxe",
    "hatchet",
    "firefighteraxe",
    "sword",
    "ak_bayonet",
    "m9a1_bayonet",
    "mosin_bayonet",
    "sks_bayonet",
    "farminghoe",
    "shovel",
    "fieldshovel",
    "boneknife",
    "iceaxe",
    "bricktrowel",
    "scimitar",
    "donerknife",
    "akinaka",
    "knife",
];

const CLOTHING_FOR_RAGS_TOKENS: &[&str] = &[
    "armband",
    "bdujacket",
    "bdupants",
    "balaclava3holes",
    "balaclavamask",
    "balaclava",
    "bandana",
    "blouse",
    "breeches",
    "canvaspantsmidi",
    "canvaspants",
    "cargopants",
    "chernarussportshirt",
    "denimjacket",
    "dress",
    "eyepatch",
    "firefighterjacket",
    "firefighterspants",
    "flag",
    "gorkaejacket",
    "gorkapants",
    "gulagjacket",
    "hikingjacket",
    "hoodie",
    "hunterpants",
    "huntingjacket",
    "jacket",
    "jeans",
    "jumpsuitjacket",
    "jumpsuitpants",
    "labcoat",
    "legscover",
    "m65jacket",
    "mansuit",
    "medicalscrubspants",
    "medicalscrubsshirt",
    "militarysweater",
    "minidress",
    "mouthrag",
    "nursedress",
    "omkjacket",
    "omkpants",
    "pants",
    "paramedicjacket",
    "paramedicpants",
    "policejacket",
    "policejacketorel",
    "policepants",
    "policepantsorel",
    "prisonuniformjacket",
    "prisonuniformpants",
    "raincoat",
    "santasbeard",
    "shemag",
    "shemagh",
    "shirt",
    "shortjeans",
    "shorts",
    "skirt",
    "slackspants",
    "sweater",
    "tshirt",
    "ttskopants",
    "ttskojacket",
    "tacticalshirt",
    "telnyashkashirt",
    "torsocover",
    "tracksuitjacket",
    "tracksuitpants",
    "usmcjacket",
    "usmcpants",
    "ushanka",
    "baseballcap",
    "beaniehat",
    "womansuit",
    "woolcoat",
    "woolglovesfingerless",
    "woolgloves",
];

fn retail_rag_quantity(classname: &str) -> f32 {
    let low = classname.trim().to_ascii_lowercase();
    let base = low.split_once('_').map_or(low.as_str(), |(b, _)| b);
    match base {
        "armband" | "bandana" | "balaclavamask" | "eyepatch" | "mouthrag" | "santasbeard"
        | "woolgloves" | "woolglovesfingerless" => 1.0,
        "tshirt" | "blouse" | "breeches" | "shortjeans" | "skirt" | "balaclava3holes"
        | "balaclava" => 2.0,
        "flag" | "minidress" => 6.0,
        "raincoat" => 5.0,
        "hoodie" | "shirt" | "sweater" | "hikingjacket" | "jumpsuitjacket" | "labcoat"
        | "mansuit" | "shemag" | "shemagh" | "tacticalshirt" | "torsocover" | "legscover" => 4.0,
        _ => 3.0,
    }
}

const KINDLING: &[&str] = &[
    "oakbark",
    "birchbark",
    "palmbark",
    "bark_oak",
    "bark_birch",
    "bark_palm",
    "rag",
    "paper",
    "giftwrappaper",
    "bandagedressing",
    "itembook",
];

const fn combine(
    id: i32,
    name: &'static str,
    a: &'static [&'static str],
    qa: f32,
    b: &'static [&'static str],
    qb: f32,
    output: &'static str,
) -> CraftingRecipe {
    CraftingRecipe {
        id,
        name,
        input_a_tokens: a,
        input_b_tokens: b,
        consume_a_qty: qa,
        consume_b_qty: qb,
        damage_a_hp: 0.,
        damage_b_hp: 0.,
        output_classname: output,
        output_count: 1,
        output_quantity: None,
    }
}

/// Built-in rules. The installed registration table determines the wire IDs when available.
pub const CRAFTING_RECIPES: &[CraftingRecipe] = &[
    combine(0, "CraftTorch", &["rag"], 1., &["woodenstick"], 1., "Torch"),
    combine(
        1,
        "CraftFireplace",
        &["woodenstick", "firewood"],
        1.,
        KINDLING,
        1.,
        "Fireplace",
    ),
    combine(
        2,
        "CraftLongTorch",
        &["rag"],
        1.,
        &["longwoodenstick"],
        1.,
        "LongTorch",
    ),
    combine(
        9,
        "CraftGhillieHood",
        &["burlapstrip"],
        2.,
        &["netting"],
        1.,
        "GhillieHood_Tan",
    ),
    combine(
        13,
        "CraftGhillieBushrag",
        &["burlapstrip"],
        4.,
        &["netting"],
        2.,
        "GhillieBushrag_Tan",
    ),
    combine(
        15,
        "CraftGhillieTop",
        &["burlapstrip"],
        6.,
        &["netting"],
        3.,
        "GhillieTop_Tan",
    ),
    combine(
        17,
        "CraftGhillieSuit",
        &["burlapstrip"],
        10.,
        &["netting"],
        4.,
        "GhillieSuit_Tan",
    ),
    combine(
        25,
        "CraftBoneHook",
        KNIFE_OR_BLADE_TOKENS,
        0.,
        &["bone"],
        1.,
        "BoneHook",
    ),
    combine(
        26,
        "CraftWoodenHook",
        KNIFE_OR_BLADE_TOKENS,
        0.,
        &["woodenstick"],
        1.,
        "WoodenHook",
    ),
    combine(
        29,
        "CraftCourierBag",
        &["burlapsack"],
        1.,
        &["rope"],
        1.,
        "CourierBag",
    ),
    combine(
        30,
        "CraftImprovisedBag",
        &["courierbag"],
        1.,
        &["woodenstick"],
        3.,
        "ImprovisedBag",
    ),
    CraftingRecipe {
        id: 4,
        name: "SharpenLongStick",
        input_a_tokens: KNIFE_OR_BLADE_TOKENS,
        input_b_tokens: &["longwoodenstick"],
        consume_a_qty: 0.0,
        damage_a_hp: 4.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "SharpWoodenStick",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 19,
        name: "CraftStoneKnife",
        input_a_tokens: &["smallstone"],
        input_b_tokens: &["smallstone", "boulder", "stone"],
        consume_a_qty: 1.0,
        damage_a_hp: 0.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "StoneKnife",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 20,
        name: "CraftRagRope",
        input_a_tokens: &["rag"],
        input_b_tokens: &["rag"],
        consume_a_qty: 6.0,
        damage_a_hp: 0.0,
        consume_b_qty: 6.0,
        damage_b_hp: 0.0,
        output_classname: "Rope",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 27,
        name: "CraftBurlapStrips",
        input_a_tokens: KNIFE_OR_BLADE_TOKENS,
        input_b_tokens: &["burlapsack"],
        consume_a_qty: 0.0,
        damage_a_hp: 3.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "BurlapStrip",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 43,
        name: "SplitLongWoodenStick",
        input_a_tokens: KNIFE_OR_BLADE_TOKENS,
        input_b_tokens: &["longwoodenstick"],
        consume_a_qty: 0.0,
        damage_a_hp: 4.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "WoodenStick",
        output_count: 1,
        output_quantity: Some(3.0),
    },
    CraftingRecipe {
        id: 52,
        name: "CraftSplint",
        input_a_tokens: &["rag", "bandagedressing"],
        input_b_tokens: &["woodenstick"],
        consume_a_qty: 4.0,
        damage_a_hp: 0.0,
        consume_b_qty: 2.0,
        damage_b_hp: 0.0,
        output_classname: "Splint",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 54,
        name: "CraftHandDrillKit",
        input_a_tokens: &["oakbark", "bark_oak", "palmbark", "bark_palm"],
        input_b_tokens: &["woodenstick"],
        consume_a_qty: 1.0,
        damage_a_hp: 0.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "HandDrillKit",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 55,
        name: "CraftHandDrillKitBirch",
        input_a_tokens: &["birchbark", "bark_birch"],
        input_b_tokens: &["woodenstick"],
        consume_a_qty: 1.0,
        damage_a_hp: 0.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "HandDrillKit",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 69,
        name: "PrepareCarp",
        input_a_tokens: KNIFE_OR_BLADE_TOKENS,
        input_b_tokens: &["carp"],
        consume_a_qty: 0.0,
        damage_a_hp: 5.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "CarpFilletMeat",
        output_count: 2,
        output_quantity: Some(250.0),
    },
    CraftingRecipe {
        id: 71,
        name: "PrepareMackerel",
        input_a_tokens: KNIFE_OR_BLADE_TOKENS,
        input_b_tokens: &["mackerel"],
        consume_a_qty: 0.0,
        damage_a_hp: 5.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "MackerelFilletMeat",
        output_count: 2,
        output_quantity: Some(250.0),
    },
    CraftingRecipe {
        id: 74,
        name: "OpenCan",
        input_a_tokens: &[
            "canopener",
            "knife",
            "kitchenknife",
            "huntingknife",
            "combatknife",
            "steakknife",
            "stoneknife",
            "boneknife",
            "fangeknife",
            "kukri",
            "cleaver",
            "sickle",
            "jambiya",
            "hatchet",
            "machete",
            "bayonet",
            "hacksaw",
            "handsaw",
            "screwdriver",
            "axe",
            "pickaxe",
            "iceaxe",
            "farminghoe",
            "shovel",
            "crowbar",
            "hammer",
            "mace",
            "pipe",
            "wrench",
            "pliers",
            "baseballbat",
            "spear",
            "pitchfork",
            "meattenderizer",
            "sword",
            "bricktrowel",
            "smallstone",
        ],
        input_b_tokens: &[
            "tacticalbaconcan",
            "bakedbeanscan",
            "peachescan",
            "spaghettican",
            "sardinescan",
            "tunacan",
            "pate",
            "lunchmeat",
            "unknownfoodcan",
            "dogfoodcan",
            "catfoodcan",
            "porkcan",
            "crabcan",
            "halvacan",
            "sarmacan",
            "pajka",
            "brisketspread",
        ],
        consume_a_qty: 0.0,
        damage_a_hp: 3.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "TacticalBaconCan_Opened",
        output_count: 1,
        output_quantity: Some(400.0),
    },
    CraftingRecipe {
        id: 75,
        name: "CraftSalineBagIV",
        input_a_tokens: &["salinebag"],
        input_b_tokens: &["startkitiv"],
        consume_a_qty: 1.0,
        damage_a_hp: 0.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "SalineBagIV",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 78,
        name: "CraftBloodBagIV",
        input_a_tokens: &["bloodbagfull"],
        input_b_tokens: &["startkitiv"],
        consume_a_qty: 1.0,
        damage_a_hp: 0.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "BloodBagIV",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 109,
        name: "CraftRag",
        input_a_tokens: KNIFE_OR_BLADE_TOKENS,
        input_b_tokens: CLOTHING_FOR_RAGS_TOKENS,
        consume_a_qty: 0.0,
        damage_a_hp: 3.5,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "Rag",
        output_count: 1,
        output_quantity: Some(4.0),
    },
    CraftingRecipe {
        id: 111,
        name: "CraftGutsRope",
        input_a_tokens: KNIFE_OR_BLADE_TOKENS,
        input_b_tokens: &["guts"],
        consume_a_qty: 0.0,
        damage_a_hp: 4.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "Rope",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 115,
        name: "CraftFenceKit",
        input_a_tokens: &["woodenstick"],
        input_b_tokens: &["rope"],
        consume_a_qty: 2.0,
        damage_a_hp: 0.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "FenceKit",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 116,
        name: "CraftWatchtowerKit",
        input_a_tokens: &["woodenstick"],
        input_b_tokens: &["rope"],
        consume_a_qty: 4.0,
        damage_a_hp: 0.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "WatchtowerKit",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 119,
        name: "CraftWoodenCrate",
        input_a_tokens: &["woodenplank"],
        input_b_tokens: &["nail"],
        consume_a_qty: 8.0,
        damage_a_hp: 0.0,
        consume_b_qty: 16.0,
        damage_b_hp: 0.0,
        output_classname: "WoodenCrate",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 120,
        name: "CraftFishingRod",
        input_a_tokens: &["longwoodenstick"],
        input_b_tokens: &["rope"],
        consume_a_qty: 1.0,
        damage_a_hp: 0.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "ImprovisedFishingRod",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 125,
        name: "CraftShelterKit",
        input_a_tokens: &["woodenstick"],
        input_b_tokens: &["rope"],
        consume_a_qty: 4.0,
        damage_a_hp: 0.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "ShelterKit",
        output_count: 1,
        output_quantity: None,
    },
    CraftingRecipe {
        id: 130,
        name: "PrepareChicken",
        input_a_tokens: KNIFE_OR_BLADE_TOKENS,
        input_b_tokens: &["deadchicken"],
        consume_a_qty: 0.0,
        damage_a_hp: 5.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "ChickenBreastMeat",
        output_count: 2,
        output_quantity: Some(250.0),
    },
];

#[inline]
fn with_lower_ascii_trim<R>(s: &str, f: impl FnOnce(&str) -> R) -> R {
    let trimmed = s.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() <= 96 {
        let mut buf = [0u8; 96];
        let mut needs_lower = false;
        for (dst, &b) in buf.iter_mut().zip(bytes.iter()) {
            if b.is_ascii_uppercase() {
                needs_lower = true;
                *dst = b + 32;
            } else {
                *dst = b;
            }
        }
        if !needs_lower {
            return f(trimmed);
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..bytes.len()]) {
            return f(lower);
        }
    }
    let owned = trimmed.to_ascii_lowercase();
    f(&owned)
}

#[inline]
fn matches_tokens_lower(low: &str, tokens: &[&str]) -> bool {
    if tokens.contains(&low) {
        return true;
    }
    tokens == CLOTHING_FOR_RAGS_TOKENS
        && low
            .split_once('_')
            .is_some_and(|(base, color)| tokens.contains(&base) && !color.is_empty())
}

pub fn lookup_recipe_by_id(recipe_id: i32) -> Option<&'static CraftingRecipe> {
    CRAFTING_RECIPES.iter().find(|r| r.id == recipe_id)
}

impl CraftIngredientInput {
    #[inline]
    fn sufficient(&self, cost: f32) -> bool {
        let qty = self.quantity.unwrap_or(1.);
        self.health_hp.is_finite()
            && self.health_hp > 0.
            && qty.is_finite()
            && qty > 0.
            && qty >= cost
    }
}

pub fn execute_crafting(
    recipe_id: Option<i32>,
    a: Option<&CraftIngredientInput>,
    b: Option<&CraftIngredientInput>,
) -> Option<CraftExecutionOutcome> {
    let (a, b) = (a?, b?);
    let (r, swapped) = with_lower_ascii_trim(&a.classname, |low_a| {
        with_lower_ascii_trim(&b.classname, |low_b| {
            let mut matched: Option<(&'static CraftingRecipe, bool)> = None;
            for r in CRAFTING_RECIPES {
                if recipe_id.is_some_and(|id| id != r.id) {
                    continue;
                }
                let found_swap = if matches_tokens_lower(low_a, r.input_a_tokens)
                    && matches_tokens_lower(low_b, r.input_b_tokens)
                    && a.sufficient(r.consume_a_qty)
                    && b.sufficient(r.consume_b_qty)
                {
                    Some(false)
                } else if matches_tokens_lower(low_b, r.input_a_tokens)
                    && matches_tokens_lower(low_a, r.input_b_tokens)
                    && b.sufficient(r.consume_a_qty)
                    && a.sufficient(r.consume_b_qty)
                {
                    Some(true)
                } else {
                    None
                };
                if let Some(swapped) = found_swap {
                    if matched.is_some() {
                        return None;
                    }
                    matched = Some((r, swapped));
                }
            }
            matched
        })
    })?;
    let (mut x, mut y) = (
        (r.consume_a_qty, r.damage_a_hp),
        (r.consume_b_qty, r.damage_b_hp),
    );
    if swapped {
        std::mem::swap(&mut x, &mut y);
    }
    let mut output_classname = r.output_classname.to_owned();
    let mut output_quantity = r.output_quantity;
    if r.name == "OpenCan" {
        let can = if swapped { a } else { b };
        let name = [
            "SardinesCan",
            "TunaCan",
            "BakedBeansCan",
            "PeachesCan",
            "SpaghettiCan",
            "Pate",
            "Lunchmeat",
            "TacticalBaconCan",
            "UnknownFoodCan",
            "DogFoodCan",
            "CatFoodCan",
            "PorkCan",
            "CrabCan",
            "HalvaCan",
            "SarmaCan",
            "Pajka",
            "BrisketSpread",
        ]
        .into_iter()
        .find(|n| can.classname.eq_ignore_ascii_case(n))?;
        output_classname = format!("{name}_Opened");
        output_quantity = Some(match name {
            "SardinesCan" => 100.,
            "TunaCan" => 250.,
            "BakedBeansCan" | "PeachesCan" | "SpaghettiCan" | "TacticalBaconCan"
            | "UnknownFoodCan" => 400.,
            _ => 200.,
        });
    }
    if r.name == "CraftRag" {
        let cloth = if swapped { a } else { b };
        output_quantity = Some(retail_rag_quantity(&cloth.classname));
    }
    let whole = matches!(
        r.name,
        "CraftSalineBagIV"
            | "CraftBloodBagIV"
            | "PrepareCarp"
            | "PrepareMackerel"
            | "PrepareChicken"
            | "CraftGutsRope"
            | "CraftRag"
    );
    Some(CraftExecutionOutcome {
        recipe_id: r.id,
        recipe_name: r.name.into(),
        output_classname,
        output_count: r.output_count,
        output_quantity,
        consume_a_qty: x.0,
        consume_all_a: x.0 > 0. && (a.quantity.is_none() || whole),
        damage_a_hp: x.1,
        consume_b_qty: y.0,
        consume_all_b: y.0 > 0. && (b.quantity.is_none() || whole),
        damage_b_hp: y.1,
    })
}

/// Single-item actions have their own action IDs, independent of recipe registration.
pub fn craft_from_action(id: i32, input: &CraftIngredientInput) -> Option<CraftExecutionOutcome> {
    let (class, cost, result) = match id {
        65 => ("rag", 2., "HandsCover_Improvised"),
        66 => ("rag", 2., "HeadCover_Improvised"),
        67 => ("rag", 2., "FeetCover_Improvised"),
        68 => ("rag", 1., "FaceCover_Improvised"),
        69 => ("rag", 6., "TorsoCover_Improvised"),
        70 => ("rag", 6., "LegsCover_Improvised"),
        71 => ("rag", 1., "EyePatch_Improvised"),
        72 => ("rope", 1., "RopeBelt"),
        73 => ("ropebelt", 1., "Rope"),
        74 => ("bone", 2., "BoneKnife"),
        75 => ("rag", 1., "Armband_White"),
        _ => return None,
    };
    if !input.classname.eq_ignore_ascii_case(class) || !input.sufficient(cost) {
        return None;
    }
    Some(CraftExecutionOutcome {
        recipe_id: -1,
        recipe_name: result.into(),
        output_classname: result.into(),
        output_count: 1,
        output_quantity: None,
        consume_a_qty: cost,
        consume_all_a: input.quantity.is_none(),
        damage_a_hp: 0.,
        consume_b_qty: 0.,
        consume_all_b: false,
        damage_b_hp: 0.,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executes_recipe_by_id_and_pair_with_tool_wear() {
        let knife = CraftIngredientInput {
            classname: "KitchenKnife".to_owned(),
            quantity: None,
            health_hp: 100.0,
        };
        let tshirt = CraftIngredientInput {
            classname: "TShirt_Black".to_owned(),
            quantity: None,
            health_hp: 80.0,
        };
        let out = execute_crafting(Some(109), Some(&knife), Some(&tshirt)).expect("CraftRag");
        assert_eq!(out.output_classname, "Rag");
        assert_eq!(out.output_quantity, Some(2.0));
        assert!(out.damage_a_hp > 0.0);
        assert!(out.consume_all_b);

        // Swapped arguments with explicit recipe_id=52 -> CraftSplint.
        let rag = CraftIngredientInput {
            classname: "Rag".to_owned(),
            quantity: Some(6.0),
            health_hp: 100.0,
        };
        let stick = CraftIngredientInput {
            classname: "WoodenStick".to_owned(),
            quantity: Some(5.0),
            health_hp: 100.0,
        };
        let splint = execute_crafting(Some(52), Some(&stick), Some(&rag)).expect("CraftSplint");
        assert_eq!(splint.output_classname, "Splint");
        assert_eq!(splint.consume_a_qty, 2.0);
        assert_eq!(splint.consume_b_qty, 4.0);

        // Pair inference with swapped args and no recipe_id -> CraftRagRope / CraftWoodenCrate.
        let nail = CraftIngredientInput {
            classname: "Nail".to_owned(),
            quantity: Some(20.0),
            health_hp: 100.0,
        };
        let plank = CraftIngredientInput {
            classname: "WoodenPlank".to_owned(),
            quantity: Some(10.0),
            health_hp: 100.0,
        };
        let crate_out =
            execute_crafting(None, Some(&nail), Some(&plank)).expect("CraftWoodenCrate");
        assert_eq!(crate_out.output_classname, "WoodenCrate");
        assert_eq!(crate_out.consume_a_qty, 16.0);
        assert_eq!(crate_out.consume_b_qty, 8.0);
    }

    #[test]
    fn open_can_preserves_matching_opened_variant() {
        let can = CraftIngredientInput {
            classname: "SardinesCan".to_owned(),
            quantity: None,
            health_hp: 100.0,
        };
        let opener = CraftIngredientInput {
            classname: "CanOpener".to_owned(),
            quantity: None,
            health_hp: 100.0,
        };
        let out = execute_crafting(Some(74), Some(&can), Some(&opener)).expect("OpenCan");
        assert_eq!(out.output_classname, "SardinesCan_Opened");
        assert_eq!(out.output_quantity, Some(100.0));
        assert!(out.consume_all_a);
        assert!(out.damage_b_hp > 0.0);
    }

    #[test]
    fn recipes_require_valid_inputs_even_for_known_ids() {
        let input = |name: &str, quantity| CraftIngredientInput {
            classname: name.into(),
            health_hp: 100.,
            quantity,
        };
        let rag = input("Rag", Some(6.));
        let stick = input("WoodenStick", Some(6.));
        assert!(execute_crafting(Some(109), None, None).is_none());
        assert!(execute_crafting(Some(109), Some(&rag), Some(&stick)).is_none());
        assert!(execute_crafting(Some(999), Some(&rag), Some(&stick)).is_none());
        assert!(execute_crafting(None, Some(&rag), Some(&stick)).is_none());
        for bad in [None, Some(3.), Some(f32::NAN), Some(f32::INFINITY)] {
            assert!(execute_crafting(Some(52), Some(&input("Rag", bad)), Some(&stick)).is_none());
        }
        for bad in ["RaggedBag", "Rag_Used", "CraftedRag"] {
            assert!(
                execute_crafting(Some(52), Some(&input(bad, Some(6.))), Some(&stick)).is_none()
            );
        }
        let mut tool = input("KitchenKnife", None);
        let fish = input("Carp", Some(200.));
        let fillet = execute_crafting(Some(69), Some(&tool), Some(&fish)).unwrap();
        assert!(fillet.consume_all_b);
        assert!(
            execute_crafting(
                Some(69),
                Some(&tool),
                Some(&input("CarpFilletMeat", Some(200.)))
            )
            .is_none()
        );
        tool.health_hp = 0.;
        assert!(execute_crafting(Some(69), Some(&tool), Some(&fish)).is_none());
        assert!(craft_from_action(65, &input("Rag", Some(1.))).is_none());
        assert_eq!(craft_from_action(65, &rag).unwrap().consume_a_qty, 2.);
    }

    #[test]
    fn builtins_have_unique_ids_and_work_in_both_orders() {
        let mut ids = std::collections::HashSet::new();
        for rule in CRAFTING_RECIPES {
            assert!(ids.insert(rule.id));
            let input = |name: &str| CraftIngredientInput {
                classname: name.into(),
                health_hp: 100.,
                quantity: Some(99.),
            };
            let a = input(rule.input_a_tokens[0]);
            let b = input(rule.input_b_tokens[0]);
            let forward = execute_crafting(Some(rule.id), Some(&a), Some(&b)).unwrap();
            let reverse = execute_crafting(Some(rule.id), Some(&b), Some(&a)).unwrap();
            assert_eq!(forward.output_classname, reverse.output_classname);
            assert_eq!(forward.consume_a_qty, reverse.consume_b_qty);
            assert_eq!(forward.damage_a_hp, reverse.damage_b_hp);
        }
    }

    #[test]
    fn craft_rag_covers_retail_tools_clothing_and_quantities() {
        let mk = |name: &str| CraftIngredientInput {
            classname: name.to_owned(),
            quantity: None,
            health_hp: 100.0,
        };
        for (tool, cloth, want_qty) in [
            ("KukriKnife", "TrackSuitPants_Red", 3.0),
            ("KitchenKnife", "TShirt_Black", 2.0),
            ("Hacksaw", "Hoodie_Green", 4.0),
            ("BrickTrowel", "Raincoat_Yellow", 5.0),
            ("BoneKnife", "Bandana_Blackpattern", 1.0),
            ("Crowbar", "MiniDress_Pink", 6.0),
            ("Jambiya", "CargoPants_Black", 3.0),
        ] {
            let out = execute_crafting(Some(109), Some(&mk(tool)), Some(&mk(cloth)))
                .unwrap_or_else(|| panic!("{tool} + {cloth} must craft rags"));
            assert_eq!(out.output_classname, "Rag");
            assert_eq!(out.output_quantity, Some(want_qty), "{tool} + {cloth}");
        }
    }
}
