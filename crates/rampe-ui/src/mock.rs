//! Stand-in data for the spike.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ready,
    Available,
    NeedsBuild,
    OtherPlatform,
    Expired,
    Refused,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Ready => "Ready",
            State::Available => "Not downloaded",
            State::NeedsBuild => "Needs building",
            State::OtherPlatform => "Not for this Mac",
            State::Expired => "Expired",
            State::Refused => "Refused",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Release {
    pub id: String,
    pub title: String,
    pub age: String,
    pub commit: String,
    pub size_mb: u32,
    pub state: State,
    pub notes: String,
}

const TITLES: [&str; 10] = [
    "Painted garden, second pass",
    "Softer shadows under the arcade",
    "Two players share one lantern",
    "Water that follows the stones",
    "Camera keeps both players in view",
    "Quieter footsteps on grass",
    "Doors remember who opened them",
    "Evening light in the court",
    "Fewer hitches when islands load",
    "A bench you can sit on",
];

const NOTES: &str = "\
The garden has a second coat of paint. Leaves catch the light from the side now, \
and the path reads clearly from the far gate.

## What to look at

- Walk from the **south gate** to the fountain. Does the path pull you along?
- Stand under the arcade at dusk. The shadows should be soft, not grey.
- Try it with two players. The camera should never cut.

## Known rough edges

1. The fountain has no sound yet.
2. Ivy on the north wall flickers at a distance.

Start it with `look=garden` to skip the menu:

```sh
rampe run sunward --variant garden
```

> Only the look changed. Movement and islands are the same as in the last release.
";

pub fn releases() -> Vec<Release> {
    (0..200usize)
        .map(|i| {
            let n = 200 - i;
            Release {
                id: format!("r-{n:04}"),
                title: TITLES[i % TITLES.len()].to_string(),
                age: match i {
                    0 => "12 min ago".into(),
                    1..=9 => format!("{} h ago", i * 2),
                    10..=17 => "yesterday".into(),
                    _ => format!("{} days ago", i / 8),
                },
                commit: format!("{:07x}", (n * 7_919_317) & 0xfff_ffff),
                size_mb: 180 + (n as u32 * 37) % 90,
                state: match i {
                    0 | 2 | 3 => State::Ready,
                    5 => State::Refused,
                    7 => State::NeedsBuild,
                    11 => State::OtherPlatform,
                    i if i > 40 => State::Expired,
                    _ => State::Available,
                },
                notes: NOTES.to_string(),
            }
        })
        .collect()
}
