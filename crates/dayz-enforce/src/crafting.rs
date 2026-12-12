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
    pub recipe_name: &'static str,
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

const KNIFE_OR_BLADE_TOKENS: &[&str] = &[
    "knife",
    "blade",
    "machete",
    "kukri",
    "fange",
    "bayonet",
    "cleaver",
    "sickle",
    "sword",
    "screwdriver",
    "axe",
];

const CLOTHING_FOR_RAGS_TOKENS: &[&str] = &[
    "tshirt",
    "shirt",
    "hoodie",
    "jacket",
    "coat",
    "sweater",
    "blouse",
    "dress",
    "skirt",
    "jeans",
    "pants",
    "trousers",
    "shorts",
    "bandana",
    "burlap",
    "armband",
    "usanka",
    "cap",
    "beanie",
    "balaclava",
];

/// Vanilla `1.30.164446` crafting recipes indexed by `PluginRecipesManagerBase` `recipe_id`
/// (`scripts.pbo` `RegisterRecipies`).
pub const CRAFTING_RECIPES: &[CraftingRecipe] = &[
    CraftingRecipe {
        id: 1,
        name: "CraftFireplace",
        input_a_tokens: &["woodenstick", "oakbark", "birchbark", "palmbark", "rag", "paper", "bandagedressing"],
        input_b_tokens: &["woodenstick", "oakbark", "birchbark", "palmbark", "rag", "paper", "bandagedressing"],
        consume_a_qty: 1.0,
        damage_a_hp: 0.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "Fireplace",
        output_count: 1,
        output_quantity: None,
    },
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
        id: 22,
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
        id: 33,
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
        id: 49,
        name: "SplitLongWoodenStick",
        input_a_tokens: KNIFE_OR_BLADE_TOKENS,
        input_b_tokens: &["longwoodenstick"],
        consume_a_qty: 0.0,
        damage_a_hp: 4.0,
        consume_b_qty: 1.0,
        damage_b_hp: 0.0,
        output_classname: "WoodenStick",
        output_count: 3,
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
        input_a_tokens: &["oakbark", "birchbark", "palmbark"],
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
        input_a_tokens: &["birchbark"],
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
            "canopener", "knife", "machete", "bayonet", "screwdriver", "axe", "pickaxe", "shovel",
            "crowbar", "hammer", "pipe", "wrench", "smallstone",
        ],
        input_b_tokens: &["tacticalbaconcan", "bakedbeanscan", "peachescan", "spaghettican", "sardinescan", "tunacan", "pate", "lunchmeat"],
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

fn matches_tokens(classname: &str, tokens: &[&str]) -> bool {
    let low = classname.trim().to_ascii_lowercase();
    !low.is_empty() && tokens.iter().any(|tok| low.contains(tok))
}

fn opened_can_classname(closed_can: &str) -> (String, f32) {
    let low = closed_can.trim().to_ascii_lowercase();
    if low == "sardinescan" {
        ("SardinesCan_Opened".to_owned(), 100.0)
    } else if low == "tunacan" {
        ("TunaCan_Opened".to_owned(), 250.0)
    } else if low == "bakedbeanscan" {
        ("BakedBeansCan_Opened".to_owned(), 400.0)
    } else if low == "peachescan" {
        ("PeachesCan_Opened".to_owned(), 400.0)
    } else if low == "spaghettican" {
        ("SpaghettiCan_Opened".to_owned(), 400.0)
    } else if low == "pate" {
        ("Pate_Opened".to_owned(), 200.0)
    } else if low == "lunchmeat" {
        ("Lunchmeat_Opened".to_owned(), 200.0)
    } else {
        ("TacticalBaconCan_Opened".to_owned(), 400.0)
    }
}

pub fn lookup_recipe_by_id(recipe_id: i32) -> Option<&'static CraftingRecipe> {
    CRAFTING_RECIPES.iter().find(|r| r.id == recipe_id)
}

pub fn execute_crafting(
    recipe_id: Option<i32>,
    a: Option<&CraftIngredientInput>,
    b: Option<&CraftIngredientInput>,
) -> Option<CraftExecutionOutcome> {
    let a_cls = a.map(|x| x.classname.as_str()).unwrap_or("");
    let b_cls = b.map(|x| x.classname.as_str()).unwrap_or("");

    let (recipe, swapped) = if let Some(id) = recipe_id
        && let Some(rec) = lookup_recipe_by_id(id)
    {
        let sw = !a_cls.is_empty()
            && !b_cls.is_empty()
            && !matches_tokens(a_cls, rec.input_a_tokens)
            && matches_tokens(a_cls, rec.input_b_tokens)
            && matches_tokens(b_cls, rec.input_a_tokens);
        (rec, sw)
    } else {
        // Infer recipe from input pair when explicit recipe_id is absent or unrecognized.
        let mut found = None;
        for rec in CRAFTING_RECIPES {
            if matches_tokens(a_cls, rec.input_a_tokens) && matches_tokens(b_cls, rec.input_b_tokens) {
                found = Some((rec, false));
                break;
            }
            if matches_tokens(a_cls, rec.input_b_tokens) && matches_tokens(b_cls, rec.input_a_tokens) {
                found = Some((rec, true));
                break;
            }
        }
        found?
    };

    let (output_classname, output_quantity) = if recipe.id == 74 {
        let can_name = if swapped { a_cls } else { b_cls };
        let (opened, qty) = opened_can_classname(can_name);
        (opened, Some(qty))
    } else {
        (recipe.output_classname.to_owned(), recipe.output_quantity)
    };

    let (consume_a_qty, damage_a_hp, consume_b_qty, damage_b_hp) = if swapped {
        (
            recipe.consume_b_qty,
            recipe.damage_b_hp,
            recipe.consume_a_qty,
            recipe.damage_a_hp,
        )
    } else {
        (
            recipe.consume_a_qty,
            recipe.damage_a_hp,
            recipe.consume_b_qty,
            recipe.damage_b_hp,
        )
    };

    let consume_all_a = consume_a_qty > 0.0 && a.and_then(|x| x.quantity).is_none();
    let consume_all_b = consume_b_qty > 0.0 && b.and_then(|x| x.quantity).is_none();

    Some(CraftExecutionOutcome {
        recipe_id: recipe.id,
        recipe_name: recipe.name,
        output_classname,
        output_count: recipe.output_count,
        output_quantity,
        consume_a_qty,
        consume_all_a,
        damage_a_hp,
        consume_b_qty,
        consume_all_b,
        damage_b_hp,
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
        assert_eq!(out.output_quantity, Some(4.0));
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
        let crate_out = execute_crafting(None, Some(&nail), Some(&plank)).expect("CraftWoodenCrate");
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
}
