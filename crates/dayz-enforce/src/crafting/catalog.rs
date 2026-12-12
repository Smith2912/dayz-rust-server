//! Index local registrations in source order. An unsupported registration still
//! occupies its wire ID. Only literal, side-effect-free recipes run generically.
use super::*;
use crate::plugin_partial::recipes_seed::{IngredientState, Slot, read_literal_init};
use crate::{Kind, tokenize};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek},
    path::Path,
};

#[derive(Debug, Default)]
pub struct RecipeCatalog {
    disabled: bool,
    entries: Vec<(String, Option<Literal>)>,
}

#[derive(Debug)]
struct Literal {
    inputs: [IngredientState; 2],
    output: String,
    count: u16,
    quantity: Option<f32>,
}

fn tokens(src: &str) -> Option<Vec<&str>> {
    Some(
        tokenize(src.as_bytes())
            .ok()?
            .into_iter()
            .filter(|t| {
                !matches!(
                    t.kind,
                    Kind::Space
                        | Kind::Newline
                        | Kind::Bom
                        | Kind::LineComment
                        | Kind::BlockComment
                )
            })
            .map(|t| &src[t.span])
            .collect(),
    )
}

fn registrations(src: &str) -> Option<Vec<String>> {
    let words = tokens(src)?;
    let mut names = Vec::new();
    for (i, word) in words.iter().enumerate() {
        if !word.eq_ignore_ascii_case("RegisterRecipe") || words.get(i + 1) != Some(&"(") {
            continue;
        }
        if words.get(i.wrapping_sub(1)) == Some(&"void") {
            continue;
        }
        let ["new", name, tail @ ..] = words.get(i + 2..)? else {
            return None;
        };
        if !matches!(tail, [")", ";", ..] | ["(", ")", ")", ";", ..]) || names.len() >= 1024 {
            return None;
        }
        names.push((*name).to_owned());
    }
    (names.first()?.eq_ignore_ascii_case("CraftTorch")
        && names.get(1)?.eq_ignore_ascii_case("CraftFireplace"))
    .then_some(names)
}

impl RecipeCatalog {
    pub fn disabled() -> Self {
        Self {
            disabled: true,
            ..Default::default()
        }
    }
    pub fn purification(&self, id: Option<i32>) -> bool {
        if self.disabled {
            return false;
        }
        if self.entries.is_empty() {
            return id.is_none();
        }
        id.and_then(|id| self.entries.get(id as usize))
            .is_some_and(|(name, _)| name.to_ascii_lowercase().contains("purify"))
    }
    pub fn load(path: &Path) -> Option<Self> {
        Self::from_reader(File::open(path).ok()?)
    }

    fn from_reader(mut file: impl Read + Seek) -> Option<Self> {
        let archive = dayz_pbo::Archive::parse_header_from_reader(&mut file).ok()?;
        let mut members = HashMap::new();
        let mut names = None;
        for entry in &archive.entries {
            let base = entry.name.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
            if !base.ends_with(".c") {
                continue;
            }
            if base.contains("recipesmanager")
                || base == "recipes.c"
                || base == "registerrecipes.c"
                || base == "registerrecipies.c"
            {
                let bytes = archive
                    .extract_member_bytes_from_reader(&mut file, &entry.name, 256 * 1024)
                    .ok()?;
                if let Some(list) = registrations(&String::from_utf8_lossy(&bytes)) {
                    if names.is_some() {
                        return None;
                    }
                    names = Some(list);
                }
            }
            members
                .entry(base)
                .and_modify(|member| *member = None)
                .or_insert(Some(&entry.name));
        }
        let mut entries = Vec::new();
        for name in names? {
            let literal = members
                .get(&format!("{}.c", name.to_ascii_lowercase()))
                .copied()
                .flatten()
                .and_then(|member| {
                    archive
                        .extract_member_bytes_from_reader(&mut file, member, 100_000)
                        .ok()
                })
                .and_then(|bytes| Literal::parse(&name, &String::from_utf8_lossy(&bytes)));
            entries.push((name, literal));
        }
        Some(Self {
            entries,
            disabled: false,
        })
    }

    pub fn registrations(&self) -> usize {
        self.entries.len()
    }
    pub fn supported(&self) -> usize {
        self.entries
            .iter()
            .filter(|(name, lit)| {
                lit.is_some()
                    || CRAFTING_RECIPES
                        .iter()
                        .any(|r| r.name.eq_ignore_ascii_case(name))
            })
            .count()
    }
    pub fn execute(
        &self,
        id: Option<i32>,
        a: &CraftIngredientInput,
        b: &CraftIngredientInput,
    ) -> Option<CraftExecutionOutcome> {
        if self.disabled {
            return None;
        }
        if self.entries.is_empty() {
            return execute_crafting(id, Some(a), Some(b));
        }
        let id = id?;
        let (name, literal) = self.entries.get(usize::try_from(id).ok()?)?;
        if let Some(rule) = CRAFTING_RECIPES
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
        {
            let mut out = execute_crafting(Some(rule.id), Some(a), Some(b))?;
            out.recipe_id = id;
            return Some(out);
        }
        literal.as_ref()?.execute(id, name, a, b)
    }
}

impl Literal {
    fn parse(name: &str, src: &str) -> Option<Self> {
        let words = tokens(src)?;
        if !words
            .windows(4)
            .any(|w| w == ["class", name, ":", "RecipeBase"])
        {
            return None;
        }
        // Never substitute literal costs for an arbitrary predicate or scripted transformation.
        for (i, &w) in words.iter().enumerate() {
            if matches!(w, "CanDo" | "Do") {
                let start = i + words[i..].iter().position(|&t| t == "{")? + 1;
                let body = words.get(start..)?;
                if !(w == "CanDo" && body.starts_with(&["return", "true", ";", "}"])
                    || w == "Do" && body.starts_with(&["}"]))
                {
                    return None;
                }
            }
        }
        let i = words
            .windows(6)
            .position(|w| w == ["override", "void", "Init", "(", ")", "{"])?;
        let j = i + words[i..].iter().position(|&w| w == "}")?;
        let start = words[i].as_ptr() as usize - src.as_ptr() as usize;
        let end = words[j].as_ptr() as usize - src.as_ptr() as usize + 1;
        let r = read_literal_init(&src.as_bytes()[start..end], name)?;
        let results = r
            .results
            .get(..usize::try_from(r.number_of_results).ok()?)?;
        let first = results.first()?;
        let Slot::Value(output) = &first.item else {
            return None;
        };
        if output.is_empty()
            || !output
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || results.iter().any(|x| x != first)
            // Literal products always spawn at full health. Only -1 disables each rule.
            || !matches!(first.set_health, Slot::Unwritten | Slot::Value(-1.0))
            || !matches!(first.inherits_health, Slot::Unwritten | Slot::Value(-1))
            || matches!(first.inherits_color, Slot::Value(0..))
            || matches!(first.replaces_ingredient, Slot::Value(0..))
        {
            return None;
        }
        let quantity = match first.set_quantity {
            Slot::Value(v) if v >= 0. => Some(v),
            _ => None,
        };
        if !r.ingredients.iter().any(|x| {
            x.destroy == Slot::Value(true) || matches!(x.add_quantity,Slot::Value(v) if v<0.)
        }) {
            return None;
        }
        Some(Self {
            inputs: r.ingredients,
            output: output.clone(),
            count: results.len() as u16,
            quantity,
        })
    }
    fn cost(spec: &IngredientState, item: &CraftIngredientInput) -> Option<(f32, bool, f32)> {
        if !spec
            .alternatives
            .iter()
            .any(|cls| cls.eq_ignore_ascii_case(&item.classname))
        {
            return None;
        }
        let qty = item.quantity.unwrap_or(1.);
        let level = crate::combat::health_level_0_to_4(item.health_hp, 100.).0 as f32;
        let valid = |min, max, v| {
            !matches!(min,Slot::Value(n) if n>=0. && v<n)
                && !matches!(max,Slot::Value(n) if n>=0. && v>n)
        };
        if !valid(spec.min_quantity, spec.max_quantity, qty)
            || !valid(spec.min_damage, spec.max_damage, level)
        {
            return None;
        }
        let cost = match spec.add_quantity {
            Slot::Value(v) if v <= 0. => -v,
            Slot::Unwritten => 0.,
            _ => return None,
        };
        let wear = match spec.add_health {
            Slot::Value(v) if v <= 0. => -v,
            Slot::Unwritten => 0.,
            _ => return None,
        };
        if !item.sufficient(cost) || matches!(spec.set_health,Slot::Value(v) if v>=0.) {
            return None;
        }
        Some((
            cost,
            spec.destroy == Slot::Value(true) || (cost > 0. && item.quantity.is_none()),
            wear,
        ))
    }
    fn execute(
        &self,
        id: i32,
        name: &str,
        a: &CraftIngredientInput,
        b: &CraftIngredientInput,
    ) -> Option<CraftExecutionOutcome> {
        let (x, y) = [(0, 1), (1, 0)].into_iter().find_map(|(i, j)| {
            Some((
                Self::cost(&self.inputs[i], a)?,
                Self::cost(&self.inputs[j], b)?,
            ))
        })?;
        Some(CraftExecutionOutcome {
            recipe_id: id,
            recipe_name: name.into(),
            output_classname: self.output.clone(),
            output_count: self.count,
            output_quantity: self.quantity,
            consume_a_qty: x.0,
            consume_all_a: x.1,
            damage_a_hp: x.2,
            consume_b_qty: y.0,
            consume_all_b: y.1,
            damage_b_hp: y.2,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn literal_recipes_require_default_result_health() {
        let parse = |rules: &str| {
            let src = format!(
                r#"class Weave : RecipeBase {{
                    override void Init() {{
                        InsertIngredient(0,"Fiber"); m_IngredientDestroy[0]=true;
                        InsertIngredient(1,"Spool"); AddResult("Fabric");
                        {rules}
                    }}
                }}"#
            );
            Literal::parse("Weave", &src)
        };
        assert!(parse("").is_some());
        assert!(parse("m_ResultSetHealth[0]=-1; m_ResultInheritsHealth[0]=-1;").is_some());
        for rule in [
            "m_ResultSetHealth[0]=0;",
            "m_ResultSetHealth[0]=40;",
            "m_ResultInheritsHealth[0]=0;",
            "m_ResultInheritsHealth[0]=1;",
            "m_ResultInheritsHealth[0]=-2;",
        ] {
            assert!(parse(rule).is_none(), "accepted {rule}");
        }
    }

    #[test]
    fn installed_order_preserves_holes_and_rejects_scripted_effects() {
        let src = r#"class TestWeave : RecipeBase {
            override void Init() {
              InsertIngredient(0,"Fiber"); m_IngredientAddQuantity[0]=-2;
              InsertIngredient(1,"Spool"); m_IngredientDestroy[1]=true;
              AddResult("Fabric"); m_ResultSetQuantity[0]=3;
            }
            override bool CanDo(){return true;}
            override void Do(){}
        }"#;
        let registration="RegisterRecipe(new CraftTorch); /* RegisterRecipe(new Skip); */
            RegisterRecipe(new CraftFireplace); RegisterRecipe(new Unknown); RegisterRecipe(new TestWeave());
            RegisterRecipe(new CraftRag);";
        let mut archive = Vec::new();
        for (name, body) in [
            ("4_World/PluginRecipesManagerBase.c", registration),
            ("4_World/TestWeave.c", src),
        ] {
            archive.extend_from_slice(name.as_bytes());
            archive.extend_from_slice(&[0; 17]);
            archive.extend_from_slice(&(body.len() as u32).to_le_bytes());
        }
        archive.extend_from_slice(&[0; 21]);
        archive.extend_from_slice(registration.as_bytes());
        archive.extend_from_slice(src.as_bytes());
        let catalog = RecipeCatalog::from_reader(std::io::Cursor::new(archive)).unwrap();
        assert_eq!(catalog.registrations(), 5);
        assert_eq!(catalog.supported(), 4);
        let input = |cls: &str, n| CraftIngredientInput {
            classname: cls.into(),
            quantity: Some(n),
            health_hp: 100.,
        };
        let tool = input("KitchenKnife", 1.);
        let cloth = input("TShirt_Green", 1.);
        assert_eq!(
            catalog
                .execute(Some(4), &tool, &cloth)
                .unwrap()
                .output_classname,
            "Rag"
        );
        assert!(catalog.execute(Some(109), &tool, &cloth).is_none());
        let (a, b) = (input("Spool", 1.), input("Fiber", 4.));
        assert!(catalog.execute(Some(2), &a, &b).is_none());
        let out = catalog.execute(Some(3), &a, &b).unwrap();
        assert_eq!(
            (
                out.output_classname.as_str(),
                out.output_quantity,
                out.consume_all_a,
                out.consume_b_qty
            ),
            ("Fabric", Some(3.), true, 2.)
        );
        assert!(catalog.execute(Some(3), &a, &input("Fiber", 1.)).is_none());
        assert!(Literal::parse("TestWeave", &src.replace("return true", "return false")).is_none());
    }
}
