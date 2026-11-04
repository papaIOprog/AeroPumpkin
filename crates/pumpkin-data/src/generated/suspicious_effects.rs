/* This file is generated. Do not edit manually. */
use crate::effect::StatusEffect;
pub struct SuspiciousEffect {
    pub effect: &'static StatusEffect,
    pub duration: i32,
}
#[must_use]
pub const fn get_suspicious_effects(item_id: u16) -> Option<&'static [SuspiciousEffect]> {
    match item_id {
        221 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::FIRE_RESISTANCE,
            duration: 60i32,
        }]),
        222 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::BLINDNESS,
            duration: 220i32,
        }]),
        220 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::SATURATION,
            duration: 7i32,
        }]),
        228 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::JUMP_BOOST,
            duration: 100i32,
        }]),
        218 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::SATURATION,
            duration: 7i32,
        }]),
        229 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::POISON,
            duration: 220i32,
        }]),
        224 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::WEAKNESS,
            duration: 140i32,
        }]),
        227 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::REGENERATION,
            duration: 140i32,
        }]),
        226 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::WEAKNESS,
            duration: 140i32,
        }]),
        219 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::NIGHT_VISION,
            duration: 100i32,
        }]),
        223 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::WEAKNESS,
            duration: 140i32,
        }]),
        231 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::NIGHT_VISION,
            duration: 100i32,
        }]),
        225 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::WEAKNESS,
            duration: 140i32,
        }]),
        230 => Some(&[SuspiciousEffect {
            effect: &StatusEffect::WITHER,
            duration: 140i32,
        }]),
        _ => None,
    }
}
