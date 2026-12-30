//! What a photo was taken with, and the ranges the library offers to narrow it down.

use serde::{Deserialize, Serialize};

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// Camera data of a photo that can be filtered by. Empty or 0: not known.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shot {
    #[serde(rename = "c", skip_serializing_if = "String::is_empty")]
    pub camera: String,
    #[serde(rename = "l", skip_serializing_if = "String::is_empty")]
    pub lens: String,
    #[serde(rename = "i", skip_serializing_if = "is_zero")]
    pub iso: u32,
    /// In tenths: 28 is f/2.8.
    #[serde(rename = "a", skip_serializing_if = "is_zero")]
    pub aperture: u32,
    /// Exposure time in microseconds.
    #[serde(rename = "s", skip_serializing_if = "is_zero")]
    pub shutter: u32,
    /// As written on the lens, in whole millimeters.
    #[serde(rename = "f", skip_serializing_if = "is_zero")]
    pub focal_length: u32,
}

/// An exposure time of `num / den` seconds as in `Shot::shutter`.
pub fn micros(num: u32, den: u32) -> u32 {
    if den == 0 { 0 } else { (f64::from(num) * 1e6 / f64::from(den)).round() as u32 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Setting {
    Iso,
    Aperture,
    Shutter,
    FocalLength,
}

/// `1/n` seconds, as cameras offer them.
const SHUTTER_SPEEDS: [u32; 12] = [1000, 800, 250, 200, 60, 50, 15, 13, 8, 4, 3, 2];

impl Setting {
    pub const ALL: [Self; 4] = [Self::Iso, Self::Aperture, Self::Shutter, Self::FocalLength];

    pub fn of(self, shot: &Shot) -> u32 {
        match self {
            Self::Iso => shot.iso,
            Self::Aperture => shot.aperture,
            Self::Shutter => shot.shutter,
            Self::FocalLength => shot.focal_length,
        }
    }

    /// Last value of each range; the last range has no end.
    fn limits(self) -> &'static [u32] {
        match self {
            Self::Iso => &[200, 800, 3200, 12800],
            Self::Aperture => &[18, 28, 56, 110],
            Self::Shutter => &[1_000, 4_000, 16_667, 66_667, 1_000_000],
            Self::FocalLength => &[24, 35, 70, 200],
        }
    }

    fn text(self, value: u32) -> String {
        match self {
            Self::Aperture if value % 10 == 0 => format!("f/{}", value / 10),
            Self::Aperture => format!("f/{}.{}", value / 10, value % 10),
            // The next speed a camera has: a range starts 1 µs after the one before ends.
            Self::Shutter => match SHUTTER_SPEEDS.iter().find(|n| micros(1, **n) >= value) {
                Some(n) => format!("1/{n}"),
                None => (value / 1_000_000).max(1).to_string(),
            },
            Self::Iso | Self::FocalLength => value.to_string(),
        }
    }
}

/// From the first to the last value, both included. Single values would make endless lists.
/// Saved searches keep the numbers, so they stay the same if other ranges are offered one day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ShotRange {
    pub setting: Setting,
    from: u32,
    to: u32,
}

impl ShotRange {
    /// The range a photo is listed under.
    pub fn of(setting: Setting, shot: &Shot) -> Option<Self> {
        let value = setting.of(shot);
        let limits = setting.limits();
        let i = limits.partition_point(|limit| *limit < value);
        let from = if i == 0 { 1 } else { limits[i - 1] + 1 };
        let to = limits.get(i).copied().unwrap_or(u32::MAX);
        (value > 0).then_some(Self { setting, from, to })
    }

    pub fn contains(&self, shot: &Shot) -> bool {
        (self.from..=self.to).contains(&self.setting.of(shot))
    }

    /// `ISO 201 – 800`, `up to f/1.8`, `above 200 mm`.
    pub fn label(&self) -> String {
        let text = |value| self.setting.text(value);
        let range = match (self.from, self.to) {
            (from, u32::MAX) => format!("above {}", text(from.saturating_sub(1))),
            (0 | 1, to) => format!("up to {}", text(to)),
            (from, to) => format!("{} – {}", text(from), text(to)),
        };
        match self.setting {
            Setting::Iso => format!("ISO {range}"),
            Setting::Aperture => range,
            Setting::Shutter => format!("{range} s"),
            Setting::FocalLength => format!("{range} mm"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_value_is_in_exactly_the_range_it_is_listed_under() {
        let label = |setting, value| {
            let mut shot = Shot::default();
            match setting {
                Setting::Iso => shot.iso = value,
                Setting::Aperture => shot.aperture = value,
                Setting::Shutter => shot.shutter = value,
                Setting::FocalLength => shot.focal_length = value,
            }
            let range = ShotRange::of(setting, &shot)?;
            assert!(range.contains(&shot) && !range.contains(&Shot::default()));
            Some(range.label())
        };
        let iso = [0, 50, 200, 201, 800, 12800, 12801].map(|v| label(Setting::Iso, v));
        let expected = [
            None,
            Some("ISO up to 200"),
            Some("ISO up to 200"),
            Some("ISO 201 – 800"),
            Some("ISO 201 – 800"),
            Some("ISO 3201 – 12800"),
            Some("ISO above 12800"),
        ];
        assert_eq!(iso, expected.map(|l| l.map(String::from)));
        assert_eq!(label(Setting::Aperture, 28).unwrap(), "f/1.9 – f/2.8");
        let shutter = [(1, 8000), (1, 1000), (10, 8000), (1, 250), (1, 60), (1, 50), (1, 1), (13, 10)];
        assert_eq!(
            shutter.map(|(num, den)| label(Setting::Shutter, micros(num, den)).unwrap()),
            [
                "up to 1/1000 s",
                "up to 1/1000 s",
                "1/800 – 1/250 s",
                "1/800 – 1/250 s",
                "1/200 – 1/60 s",
                "1/50 – 1/15 s",
                "1/13 – 1 s",
                "above 1 s"
            ]
        );
        assert_eq!((micros(1, 0), micros(u32::MAX, 1)), (0, u32::MAX));
        assert_eq!(label(Setting::Aperture, 160).unwrap(), "above f/11");
        assert_eq!(label(Setting::FocalLength, 50).unwrap(), "36 – 70 mm");
    }
}
