//! Timed horticulture and liquid rules shared by server actions and portable tests.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Crop {
    pub(crate) seed: &'static str,
    pub(crate) produce: &'static str,
    pub(crate) watered: Option<u64>,
    pub(crate) fertilized: bool,
    pub(crate) treated: bool,
}

impl Crop {
    pub(crate) fn plant(class: &str) -> Option<Self> {
        let (seed, produce) = match class {
            "tomatoseeds" => ("TomatoSeeds", "Tomato"),
            "zucchiniseeds" => ("ZucchiniSeeds", "Zucchini"),
            "pepperseeds" => ("PepperSeeds", "GreenBellPepper"),
            "pumpkinseeds" => ("PumpkinSeeds", "Pumpkin"),
            "potatoseed" => ("PotatoSeed", "Potato"),
            _ => return None,
        };
        Some(Self {
            seed,
            produce,
            watered: None,
            fertilized: false,
            treated: false,
        })
    }
    pub(crate) fn yield_at(self, now: u64) -> u8 {
        let Some(start) = self.watered else { return 0 };
        let growth = if self.fertilized { 300_000 } else { 600_000 };
        if now.saturating_sub(start) < growth {
            0
        } else {
            2 + self.fertilized as u8 + self.treated as u8
        }
    }
}

pub(crate) fn transfer(source: f32, destination: f32, capacity: f32) -> Option<(f32, f32)> {
    if ![source, destination, capacity]
        .iter()
        .all(|v| v.is_finite() && *v >= 0.)
    {
        return None;
    }
    let amount = source.min(capacity - destination);
    (amount > 0.).then_some((source - amount, destination + amount))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cultivation_needs_water_and_time() {
        assert!(Crop::plant("tomato").is_none());
        let mut crop = Crop::plant("tomatoseeds").unwrap();
        assert_eq!((crop.seed, crop.produce), ("TomatoSeeds", "Tomato"));
        assert_eq!(crop.yield_at(1_000_000), 0);
        crop.watered = Some(100);
        assert_eq!(crop.yield_at(600_099), 0);
        assert_eq!(crop.yield_at(600_100), 2);
        crop.fertilized = true;
        crop.treated = true;
        assert_eq!(crop.yield_at(300_100), 4);
    }
    #[test]
    fn liquids_preserve_total_and_capacity() {
        assert_eq!(transfer(500., 900., 1000.), Some((400., 1000.)));
        assert_eq!(transfer(150., 0., 2000.), Some((0., 150.)));
        assert!(transfer(0., 200., 1000.).is_none());
        assert!(transfer(5., 1000., 1000.).is_none());
        assert!(transfer(f32::NAN, 0., 1000.).is_none());
    }
}
