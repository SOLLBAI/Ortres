//! The colours a project's icon can have (`projectIconColors.ts`): Tailwind 600 on light, 400 on
//! dark.

use gpui_kit::{Hsla, rgb};

use super::Appearance;

pub fn project_icon(name: &str, appearance: Appearance) -> Hsla {
    let (light, dark) = match name {
        "red" => (0xdc2626, 0xf87171),
        "orange" => (0xea580c, 0xfb923c),
        "amber" => (0xd97706, 0xfbbf24),
        "yellow" => (0xca8a04, 0xfacc15),
        "lime" => (0x65a30d, 0xa3e635),
        "green" => (0x16a34a, 0x4ade80),
        "emerald" => (0x059669, 0x34d399),
        "teal" => (0x0d9488, 0x2dd4bf),
        "cyan" => (0x0891b2, 0x22d3ee),
        "sky" => (0x0284c7, 0x38bdf8),
        "blue" => (0x2563eb, 0x60a5fa),
        "indigo" => (0x4f46e5, 0x818cf8),
        "violet" => (0x7c3aed, 0xa78bfa),
        "purple" => (0x9333ea, 0xc084fc),
        "fuchsia" => (0xc026d3, 0xe879f9),
        "pink" => (0xdb2777, 0xf472b6),
        "rose" => (0xe11d48, 0xfb7185),
        _ => (0x4b5563, 0x9ca3af),
    };
    rgb(match appearance {
        Appearance::Dark => dark,
        Appearance::Light => light,
    })
    .into()
}
