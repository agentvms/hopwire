// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The 256 words of a pairing code (`docs/pairing.md`, section 1): lower-case ASCII, 3 to 8 letters, none a prefix of another,
//! so a person can type the start of a word and a typo is caught locally. Two words carry 16 bits.

pub const WORDS: [&str; 256] = [
    "acorn", "amber", "anchor", "apple", "arrow", "aspen", "atlas", "badge", "baker", "bamboo",
    "banner", "barrel", "basil", "beach", "beacon", "berry", "birch", "bison", "blade", "blaze",
    "bloom", "boat", "bolt", "bonus", "brave", "bread", "bridge", "brook", "brush", "cabin",
    "cable", "cactus", "camel", "candle", "canoe", "canyon", "cargo", "carpet", "castle", "cavern",
    "cedar", "chalk", "cherry", "cider", "cipher", "circle", "cliff", "clock", "cloud", "clover",
    "coast", "cobalt", "comet", "comma", "copper", "coral", "cosmos", "cotton", "crane", "crater",
    "creek", "crown", "crystal", "curve", "dagger", "daisy", "dawn", "delta", "desert", "dolphin",
    "dragon", "drift", "drum", "dune", "eagle", "earth", "ebony", "echo", "elm", "ember", "engine",
    "fable", "fabric", "falcon", "feather", "fern", "ferry", "field", "finch", "fjord", "flame",
    "flint", "flower", "forest", "fossil", "fox", "frost", "galaxy", "garden", "garlic", "gecko",
    "ginger", "glacier", "globe", "gold", "grain", "granite", "grape", "gravel", "grove", "guitar",
    "hammer", "harbor", "harvest", "hazel", "heron", "hill", "hobby", "honey", "horizon", "inlet",
    "iris", "island", "ivory", "jacket", "jade", "jasmine", "jewel", "jolly", "jungle", "juniper",
    "kayak", "kelp", "kettle", "kite", "lagoon", "lantern", "laurel", "lava", "lemon", "lilac",
    "linen", "lion", "lotus", "lunar", "lynx", "magnet", "mango", "maple", "marble", "marlin",
    "meadow", "melon", "mirror", "moon", "moss", "mountain", "nectar", "needle", "nest", "noble",
    "north", "nova", "oasis", "ocean", "olive", "onyx", "opal", "orange", "orbit", "orchid",
    "otter", "oyster", "paddle", "panda", "paper", "pearl", "pebble", "pepper", "piano", "pine",
    "planet", "plum", "polar", "pond", "poppy", "prairie", "prism", "pumpkin", "quartz", "quasar",
    "quill", "rabbit", "rain", "raven", "reef", "ribbon", "ridge", "river", "robin", "rocket",
    "rose", "saddle", "sage", "sailor", "salmon", "sand", "sapphire", "scarlet", "shadow", "shell",
    "sierra", "silver", "sketch", "sky", "slate", "snow", "spark", "spice", "spruce", "star",
    "stone", "storm", "summer", "sunset", "swan", "tablet", "tango", "thistle", "thunder", "tiger",
    "timber", "topaz", "tower", "trail", "tulip", "tundra", "turtle", "umber", "unity", "valley",
    "vapor", "velvet", "violet", "walnut", "water", "wheat", "willow", "window", "winter", "wolf",
    "yacht", "yellow", "zebra", "zenith", "zephyr",
];

#[cfg(test)]
mod tests {
    use super::WORDS;

    #[test]
    fn the_list_has_the_properties_the_spec_states() {
        assert_eq!(WORDS.len(), 256);
        for (i, w) in WORDS.iter().enumerate() {
            assert!((3..=8).contains(&w.len()), "{w}: length");
            assert!(w.bytes().all(|b| b.is_ascii_lowercase()), "{w}: letters");
            for (j, o) in WORDS.iter().enumerate() {
                assert!(
                    i == j || !o.starts_with(w),
                    "{w} is a prefix of {o} (or a repeat)"
                );
            }
        }
    }
}
