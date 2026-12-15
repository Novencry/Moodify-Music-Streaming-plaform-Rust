//! Network service clients. Phase 4 lands them in dependency order
//! (lyrics race → radio → Spotify matching → …) behind provider traits;
//! the `.arch` JS engine (Phase 7) plugs in here last.
