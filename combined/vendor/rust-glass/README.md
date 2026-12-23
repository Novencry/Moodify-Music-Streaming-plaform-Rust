# rust-glass 0.4.0 for FearLink

Local source for the Cargo patch in `../../Cargo.toml`, based on
[MasterKPG/rust-glass at 92ca11a5](https://github.com/MasterKPG/rust-glass/tree/92ca11a5902f4804cac4dda4d287b0f44c18914d/crates/rust-glass).
The upstream MIT and Apache 2.0 licenses are included. The package fields
inherited from the original workspace are set directly in Cargo.toml.

FearLink changes

- `theme.rs` and `context.rs` allow keyboard navigation without a focus ring.
  The appearance cache forgets old backdrop statistics on theme changes,
  including when a panel has been hidden.
- `widgets/thumb.rs` remembers the thumb width at pointer down, keeps the
  grab offset and computes the destination from the release event. Tab bars,
  segments, sliders and switches use the same gesture handling.
- Tab and segment tap timing applies only to the lens. Native input, the
  frame clock and the rest of the interface remain untouched.

Run `npm --workspace app run test:ui` from the FearLink root after updating.

