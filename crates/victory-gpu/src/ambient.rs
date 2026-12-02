//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! That assumption is the fault that shows as this ("there is
//! lighting only when a light source is in the camera's view"): a room lit
//! by one window goes dark and grainy a second after the window leaves the
//! picture. `VICTORY_AMBIENT_HOLD=<seconds>[,<share>]` ([`hold`], off by
//! default) holds the light the picture sent out when it sent out the most,
//! and gives every surface at least a share of it while the picture itself
//! has less. Ported from our tree (2026-11-30), where at 45 the dark room of
//! a house stayed lit when its window left the picture.
//!
//! With the builder running the title's rays find something and its traced
//! diffuse light is its own; but while the structures its rays walk are
//! partly wrong, that light flickers and goes black indoors (walls and
//! ceilings under lit lamps). `VICTORY_AMBIENT_RT=<least>,<most>` (off by
//! default, [`rt_band`]) keeps the diffuse stand-in on with rays too, and
//! keeps what the resolve left between `least` and `most` times the
//! estimate (`VICTORY_AMBIENT`'s share: without one, or with a constant,
//! the band does nothing); reflections and the air stay the title's then,
//! and `VICTORY_PROBE_NEUTRAL` does not replace the traced light.
//! From avatarmanz/VIctory-7900XTX 77137b9 and 126acb3 (GPL-3.0-or-later),
//! which ships it at 0.7,1.5.
//!
//! `VICTORY_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `VICTORY_PROBE_NEUTRAL=<level>` replaces diffuse screen-probe light with
//! neutral irradiance (positive finite, capped at 2; unset/0: unchanged).
//! This opt-in workaround removes stale flashing colour and valid indirect
//! colour alike. It follows only direct, nonempty diffuse resolves, requires
//! the existing stand-in to be enabled, and does not read depth or UI pixels.
//!
//! `VICTORY_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//! `VICTORY_AMBIENT_ONCE=1`: one bounce of the title's own light, without the
//! stand-in's light coming back to it ([`once`]).
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `VICTORY_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//! `VICTORY_AMBIENT_ALPHA` ([`probes`], off by default) bounds the same way
//! the volume see-through things (the dust motes) take their light from.
//!
//! Reflections are traced too, at half the picture's size: rays the
//! title's screen-space march resolves (`CS_ResolveScreenSpace`) take the
//! light seen on screen; the others go to the structures, find nothing, and
//! `CS_RayMiss` gives each the sky's light from the sky's cube maps (in a
//! cutscene frame, capture haze2: 10 to 30 against 0.01 to 0.1 for the room
//! the eyes and floors are in, and blue). `VICTORY_AMBIENT_SPECULAR` puts in,
//! right after that program, the same estimate taken along the reflected
//! direction ([`Role::Miss`]); the screen-space resolve that comes next
//! still writes what it found over it.

use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Gives the reflection rays that found nothing the sky's light
    /// (`CS_RayMiss`, not `CS_RayMiss_Volumetrics` nor the screen probes').
    Miss,
    /// Filters the light of the see-through layer's probes
    /// (`indirect_light_probes:CS_SpatialFilterAlpha`): the last program that
    /// writes the volume particles take their light around from
    /// ([`probes`]). Ported from our tree (2026-11-30).
    Probes,
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_SpatialFilterAlpha") {
        Some(Role::Probes)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if is_miss(container) {
        Some(Role::Miss)
    } else {
        None
    }
}

/// `CS_RayMiss_` and the eight hex digits of a variant's hash.
fn is_miss(container: &[u8]) -> bool {
    const NAME: &[u8] = b"CS_RayMiss_";
    container.windows(NAME.len() + 9).any(|w| {
        w.starts_with(NAME) && w[NAME.len()..NAME.len() + 8].iter().all(u8::is_ascii_hexdigit) && w[NAME.len() + 8] == b'_'
    })
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where the see-through layer's light is as `CS_SpatialFilterAlpha` writes
/// it (a volume of 32x16x64 cells, R11G11B10; the fourth entry of the
/// program's own table in the recorded frame `pic8`, slots 207:1000; the
/// entry before it is the volume of directions, RGBA8). Ported from our tree
/// (2026-11-30); the place is the translated table's, to be checked once
/// against upstream's translation (`--slots 207:1000` on a replay).
pub(crate) const PROBES: (u8, u32) = (1, 24);
/// Where the miss program writes the reflected light (R11G11B10, half the
/// picture's size) and where it reads the depth it is given (a 32-bit depth
/// of the picture's size).
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);
pub(crate) const MISS_DEPTH: (u8, u32) = (0, 1000);
/// The miss program's first root constant: which surfaces its rays are of.
pub(crate) const MISS_OPAQUE: u32 = 0;
pub(crate) const MISS_ALPHA: u32 = 1;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| parse(&std::env::var("VICTORY_AMBIENT").unwrap_or_default()))
}

/// Whether the stand-in runs after the title's program of `role`: set, and
/// the title's rays find nothing; or, with them, the band asked for, the
/// estimate on and the program one of the diffuse light's ([`runs`]). With
/// no stand-in set the builder is not asked (asking it can make its
/// pipelines).
pub(crate) fn on(role: Role) -> bool {
    let set = set();
    if set == Set::Off && specular().is_none() {
        return false;
    }
    if !asked(role, probes().multiple) {
        return false;
    }
    let builder = crate::pipeline::builder_runs();
    runs(role, true, matches!(set, Set::Estimate(_)), builder, builder && band_now().is_some())
}

/// Whether a role that has a switch of its own is asked for: the probes'
/// ([`Role::Probes`]) only with `VICTORY_AMBIENT_ALPHA`'s `multiple` above 0
/// (ported from our tree, 2026-11-30, where the gate sat in [`after`] only).
/// Asked here, before `draw.rs` looks up the tables: unasked, the title's
/// `CS_SpatialFilterAlpha` goes on exactly as upstream has it, and a place
/// that does not fit its tables does not spend the once-only warnings the
/// other roles share. Every other role: yes.
fn asked(role: Role, alpha: f32) -> bool {
    role != Role::Probes || alpha > 0.0
}

/// [`on`] from what it depends on: `any` stand-in set, the diffuse one an
/// `estimate`, the `builder` running, the `band` asked for. Frames where the
/// builder rests count as frames without rays, as for `VICTORY_AMBIENT`.
fn runs(role: Role, any: bool, estimate: bool, builder: bool, band: bool) -> bool {
    if builder {
        band && estimate && matches!(role, Role::Resolve | Role::Radiance)
    } else {
        any
    }
}

/// With ray tracing (`VICTORY_AMBIENT_RT=<least>,<most>`; unset: off, the
/// title's own light whenever the builder runs): the diffuse light the
/// title's resolve leaves is kept between `least` and `most` times the
/// estimate, its detail inside the band, its swings and black rooms not.
/// The estimate is `VICTORY_AMBIENT`'s share (`victory play` sets 0.8): with
/// it unset or a constant, the band does nothing, and says so once.
/// (77137b9's third field, a share of its own, is not taken.)
#[derive(Clone, Copy, PartialEq, Debug)]
struct Band {
    least: f32,
    most: f32,
}

/// What `VICTORY_AMBIENT_RT` is when only `VICTORY_AB` names it.
#[cfg(feature = "diagnostics")]
const BAND: Band = Band { least: 0.7, most: 1.5 };

fn parse_band(set: &str) -> Option<Band> {
    let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0));
    let least = parts.next().flatten()?;
    // The top is never under the floor; a missing top is four times, as without rays.
    let most = parts.next().flatten().unwrap_or(4.0).max(least).max(1e-3);
    Some(Band { least, most })
}

fn rt_band() -> Option<Band> {
    static SET: OnceLock<Option<Band>> = OnceLock::new();
    *SET.get_or_init(|| {
        let text = std::env::var("VICTORY_AMBIENT_RT").ok()?;
        let Some(band) = parse_band(&text) else {
            tracing::warn!(set = %text, "VICTORY_AMBIENT_RT is not <least>,<most>: no band");
            return None;
        };
        if !matches!(set(), Set::Estimate(_)) {
            tracing::warn!("VICTORY_AMBIENT_RT needs VICTORY_AMBIENT=<share> (the estimate): no band");
            return None;
        }
        if text.split(',').count() > 2 {
            tracing::warn!(set = %text, "VICTORY_AMBIENT_RT: only <least>,<most> are taken");
        }
        tracing::info!(least = band.least, most = band.most, "the stand-in keeps the traced indirect light in a band (VICTORY_AMBIENT_RT)");
        Some(band)
    })
}

/// The band now: with `VICTORY_AB` naming `VICTORY_AMBIENT_RT` (diagnostics
/// builds), on and off while the title runs, at its value or 0.7,1.5.
fn band_now() -> Option<Band> {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_AMBIENT_RT") {
        return on.then(|| rt_band().unwrap_or(BAND));
    }
    rt_band()
}

/// The multiples of the estimate the title's leftover light is kept
/// between ([`bounds_of`]).
fn bounds() -> (f32, f32) {
    match band_now() {
        Some(band) => bounds_of(Some(band), crate::pipeline::builder_runs()),
        None => bounds_of(None, false),
    }
}

/// With rays and a band, the band's; else at least the estimate and at most
/// four times it.
fn bounds_of(band: Option<Band>, builder: bool) -> (f32, f32) {
    match band {
        Some(b) if builder => (b.least, b.most),
        _ => (1.0, 4.0),
    }
}

/// `VICTORY_AMBIENT_SPECULAR=<share>[,<sky>]`: reflections whose rays found
/// nothing take `share` of the estimate along the reflected direction
/// instead of the sky's light; `sky` (0 to 1, 0 if not given) of them stays
/// the title's sky, made no brighter than the estimate. Unset or 0: the
/// title's sky.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Specular {
    share: f32,
    sky: f32,
}

fn parse_specular(set: &str) -> Option<Specular> {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let share = parts.next().flatten().filter(|v| *v > 0.0)?;
    let sky = parts.next().flatten().map_or(0.0, |v| v.clamp(0.0, 1.0));
    Some(Specular { share, sky })
}

fn specular() -> Option<Specular> {
    static SET: OnceLock<Option<Specular>> = OnceLock::new();
    *SET.get_or_init(|| parse_specular(&std::env::var("VICTORY_AMBIENT_SPECULAR").unwrap_or_default()))
}

/// `VICTORY_AMBIENT_ONCE=1`: the estimate is one bounce of the light the
/// title's own lighting put there, not of the stand-in's too.
///
/// The light the visible surfaces send out (the estimate's source) is that of
/// the frame before, which the stand-in had raised: its own light comes back
/// to it, reflected. With a share `level` of what surfaces send out, and
/// surfaces sending out a share `a` of the light they get (`e` their own),
/// the light settles at `level * e / (1 - level * a)` instead of
/// `level * (a * l + e)`: at 0.8 and walls that send out 0.6, 1.9 times
/// one bounce, more near pale surfaces and lamps (the overexposed rooms).
/// With this switch the raise notes, at the 25 places of each cell that the
/// next keep reads, which share of the light there is the title's own; the
/// keep counts each place's light by that share. Light that is the
/// surface's own (lamps) is counted down as well where the stand-in raised
/// it: shortcut, no albedo to tell the two apart.
fn once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_ONCE").is_some_and(|v| v == "1"))
}

/// The most the air scatters, as a multiple of the light around
/// (`VICTORY_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_AIR").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

/// A bound on light the title has, as `<multiple>[,<floor>]` says it: a
/// multiple of the light around, and a floor the bound never goes under, in
/// the units of the image bounded (0: none). Ported from our tree
/// (2026-11-30), where `VICTORY_AMBIENT_AIR` and `VICTORY_AMBIENT_MOST` took
/// it too; here only [`probes`] does (upstream's [`air`] has no floor).
#[derive(Clone, Copy, PartialEq, Debug)]
struct Bound {
    multiple: f32,
    floor: f32,
}

/// `<multiple>[,<floor>]`; `unset` is the multiple where none is given (or
/// one that is no number, or negative). The floor is 0 where none is given.
fn parse_bound(set: &str, unset: f32) -> Bound {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0));
    let multiple = parts.next().flatten().unwrap_or(unset);
    let floor = parts.next().flatten().unwrap_or(0.0);
    Bound { multiple, floor }
}

/// The most light around the see-through layer's probes hold, as a multiple
/// of the light around the stand-in knows
/// (`VICTORY_AMBIENT_ALPHA=<multiple>[,<floor>]`; unset or 0, the default:
/// what the title has, bit for bit).
///
/// The title lights see-through things (particles through their light atlas,
/// `ptfx_CS_lightAtlas_NonLocalLights_Sprite`) from a volume of 32x16x64 cells
/// before the camera, which its probes fill by rays. Without the structures
/// every ray finds the sky, so the volume holds the sky's light indoors too
/// (a house by day, recorded frame `pic8`: 20, 28, 35 in the mean,
/// where the room's surfaces send out 0.01 to 0.1), and each dust mote in a
/// room is a white speck. Bounded right after the last program that writes
/// the volume ([`Role::Probes`]) by the air's pass (`clear_air`): to a
/// multiple of the room's light near the camera, of what the picture shows in
/// that direction far from it. Out of doors the light around is the sky's
/// and the bound does not bite.
///
/// Ported from our tree (2026-11-30), measured there in a house interior:
/// specks standing more than 12 levels above their ground fell from 79 a
/// saved frame to 9 at 2 and to 1-8 at 5 and 10,
/// none above 35; the frame's time unchanged (37.2 ms against 37.8). Not
/// looked at: particles out of doors. With the structure builder running
/// this never runs ([`runs`]).
fn probes() -> Bound {
    static SET: OnceLock<Bound> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = parse_bound(&std::env::var("VICTORY_AMBIENT_ALPHA").unwrap_or_default(), 0.0);
        if set.multiple > 0.0 {
            tracing::info!(
                multiple = set.multiple,
                floor = set.floor,
                "the stand-in bounds the light around see-through things (particles) by this multiple of the light around, and never under this floor (VICTORY_AMBIENT_ALPHA)"
            );
        }
        set
    })
}

/// `VICTORY_AMBIENT_HOLD=<seconds>[,<share>]` (unset or 0, the default:
/// nothing is held, the picture bit for bit as without it): the stand-in
/// holds the light the picture sent out when it sent out the most (its mean
/// over the whole picture), and every surface gets at least `share` of it
/// (0.7 where none is given) while the estimate from what is on screen now is
/// less. What is held falls to a third in `seconds`.
///
/// Why. The estimate is made of what the screen shows. A room lit by one
/// window is lit while the window is in the picture and dark a second after
/// it has left (the slow mean follows in 25 frames and counts for a fifth),
/// though the window lights the room all the same. The picture's own mean
/// while its source was in view is the nearest thing to that light the
/// stand-in has.
///
/// What it does not know is where the camera is, so three rules stand in
/// for that: time takes what is held away (`seconds`); a cut, by which most
/// of the picture's cells lie at another depth than a frame before, takes
/// all of it at once; and light taken out of doors (four tenths of the
/// picture far away) goes within a second in a room (under a twelfth far
/// away). What is left to go wrong: a dark room entered from a lit one
/// keeps the lit one's light for `seconds`.
///
/// Ported from our tree (2026-11-30), where at 45 the dark room of the
/// house stayed lit when its window left the picture (run pic7, the
/// view away from the windows: brightness 75 against 60 without). Only
/// without rays: with the structure builder running (`VICTORY_AMBIENT_RT`'s
/// band) nothing is held ([`extra_words`]); whether it should be is not
/// decided. And only with the estimate (`VICTORY_AMBIENT=<share>`),
/// whose resolve places the cells from the scene's depth every frame.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Hold {
    seconds: f32,
    share: f32,
}

fn parse_hold(set: &str) -> Option<Hold> {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let seconds = parts.next().flatten().filter(|v| *v > 0.0)?;
    let share = parts.next().flatten().filter(|v| *v > 0.0).unwrap_or(0.7).min(4.0);
    Some(Hold { seconds, share })
}

fn hold() -> Option<Hold> {
    static SET: OnceLock<Option<Hold>> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = parse_hold(&std::env::var("VICTORY_AMBIENT_HOLD").unwrap_or_default());
        if let Some(Hold { seconds, share }) = set {
            tracing::info!(
                seconds,
                share,
                "the stand-in holds the light the picture sent out while its source was in view (VICTORY_AMBIENT_HOLD)"
            );
        }
        set
    })
}

/// What is left of the light held since the keep before this one: a third
/// after `seconds`, by the clock (frames are not of one length).
fn hold_left(seconds: f32) -> f32 {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let now = std::time::Instant::now();
    let since = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace(now);
    let passed = since.map_or(0.0, |was| now.duration_since(was).as_secs_f32());
    left_after(passed, seconds)
}

/// See [`hold_left`]; a pause (a menu, a load) counts for half a second.
fn left_after(passed: f32, seconds: f32) -> f32 {
    (-passed.clamp(0.0, 0.5) / seconds.max(1e-3)).exp()
}

/// Opt-in chromatic probe-garbage scrub (`VICTORY_AMBIENT_CHROMA_SCRUB=1`; off
/// by default): drops acid-green and electric-cyan spikes left by unbuilt or
/// stale screen probes on thin foliage edges while preserving neutral daylight,
/// blue sky, coastal/deep water tones, warm lighting, and natural foliage
/// bounce.
fn chroma_scrub() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| chroma_scrub_for(std::env::var_os("VICTORY_AMBIENT_CHROMA_SCRUB").as_deref()))
}

fn chroma_scrub_for(env: Option<&std::ffi::OsStr>) -> bool {
    env.is_some_and(|v| v == "1")
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("VICTORY_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=17, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
// After `least`: of the light held (VICTORY_AMBIENT_HOLD) what is left of it
// a frame on and the share of it every surface has at least (0: nothing is
// held), then the floor the volume's bound never goes under (the probes'
// volume, VICTORY_AMBIENT_ALPHA; 0: none, as for the air).
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float once;
    uint chroma_scrub;
    float least;
    float hold; float hold_share;
    float air_floor;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are, from SHARES on the share of the title's own
// light at each of the 25 places of a cell the keep reads (x; y: written).
#define SHARES (2 * CELLS + 1)
// Behind those (VICTORY_AMBIENT_HOLD): the light held (the most the picture
// sent out, less what time took), how much of the picture was far away when
// it was taken, and from DEPTHS on how far each cell was a frame ago.
#define HELD (SHARES + 25 * CELLS)
#define DEPTHS (HELD + 2)
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        c /= max(1.0, dot(c, LUMA) / 20.0);
        // Not the stand-in's own light, reflected (`once`).
        float4 share = cells[SHARES + (at.y * CX + at.x) * 25 + y * 5 + x];
        sum += once > 0.0 && share.y > 0.0 ? c * saturate(share.x) : c;
    }
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0;
    for (uint i = 0; i < CELLS; i++) sum += cells[i].rgb;
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, follow) : now, 1.0);
    if (hold_share > 0.0) {
        // How much of the picture is somewhere else than a frame ago, and
        // how much of it is far away (the sky, the end of a street).
        uint had = 0, moved = 0, far = 0;
        for (uint j = 0; j < CELLS; j++) {
            float z = cells[CELLS + 1 + j].z;
            float before = cells[DEPTHS + j].x;
            if (before > 0.0) {
                had++;
                if (abs(z - before) > 0.3 * min(z, before)) moved++;
            }
            if (z >= 200.0) far++;
            cells[DEPTHS + j] = float4(z, 0.0, 0.0, 0.0);
        }
        float far_now = float(far) / CELLS;
        float4 held = cells[HELD];
        float far_then = cells[HELD + 1].x;
        // A cut (most of the picture is another place): nothing of the
        // place before is held.
        bool cut = had > 0 && moved * 10 > had * 7;
        // Taken out of doors, and this is a room: the daylight is not the
        // room's, and goes within a second.
        bool indoors = far_then > 0.4 && far_now < 0.08;
        float3 left = held.a > 0.0 && !cut ? held.rgb * (indoors ? min(hold, 0.85) : hold) : 0.0;
        if (dot(now, LUMA) >= dot(left, LUMA)) {
            cells[HELD] = float4(now, 1.0);
            cells[HELD + 1] = float4(far_now, 0.0, 0.0, 0.0);
        } else {
            cells[HELD] = float4(left, 1.0);
        }
    }
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cells[CELLS + 1 + i];
        float3 L = cells[i].rgb;
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25 * r2);
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
    }
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    float far = float(at.z) / float(d);
    // The room as the last seconds showed it, or as it was while its light
    // was in view (`hold_share`, VICTORY_AMBIENT_HOLD).
    float around = dot(cells[CELLS].rgb, LUMA);
    if (hold_share > 0.0) around = max(around, hold_share * dot(cells[HELD].rgb, LUMA));
    float cap = air * lerp(around, dot(seen_there, LUMA), far);
    // Never under the floor (the probes' volume, VICTORY_AMBIENT_ALPHA).
    if (air_floor > 0.0) cap = max(cap, air_floor);
    float3 c = scattered[at];
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef REFLECT
RWTexture2D<float3> reflected : register(u0);
// Each texel of the reflections' image (half the picture's size): the light
// the points around send along the reflected direction, as `raise` takes it
// along the normal; `level` is the share, `constant` the share of the
// title's sky kept, made no brighter than that.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    // Nothing is reflected by the sky.
    if (c.z >= 999.0) return;
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float wgt = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    // Radiance from the first moments: three times the direction's share
    // for an even spread of directions, a little less for a smooth image.
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2);
    // As in `raise`: no less than the share of the light held.
    if (hold_share > 0.0) {
        float3 kept = hold_share * cells[HELD].rgb;
        if (dot(kept, LUMA) > dot(found, LUMA)) found = kept;
    }
    found = found * level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef BOUND
RWTexture2D<float3> reflected : register(u0);
// The same image where the scene's depth was not among the program's tables
// (no point, no normal, so no reflected direction): each texel takes the
// light the points around the surface seen there hold, whatever its
// direction, and the room's slow mean before any point was gathered
// (`strength`: 1 once they were). `level` and `constant` as above.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void bound_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float3 found = cells[CELLS].rgb;
    if (strength > 0.0) {
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        found = lerp(seen_there, found, 0.2);
    }
    found *= level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is (as in beloooo's cd9f78ce).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2);
    // The light the picture sent out while its source was in view, where
    // this view has less (`VICTORY_AMBIENT_HOLD`): the window behind the
    // camera still lights the room. Even, as it has no direction.
    if (hold_share > 0.0) {
        float3 kept = hold_share * cells[HELD].rgb;
        if (dot(kept, LUMA) > dot(found, LUMA)) found = kept;
    }
    found = found * level * open;
    found = (isnan(found) || isinf(found)) ? 0.0 : max(found, 0.0);
    float3 was = unpack(light[p]);
    was = (isnan(was) || isinf(was)) ? 0.0 : max(was, 0.0);
    // Magenta/violet garbage the probes' memory held (green far under red and
    // blue): dropped, as VIctory-Belobug-AMD does (ambient.rs, "Filter magenta
    // garbage probes"). Seen on an RTX 5080 as a purple-blue glow on a lit
    // sheet of paper in the prison cell; not an AMD-only fault.
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    // And the bluer kind of it (blue over 2.5x green and over red): left as
    // a faint violet by the line above. The sky's light keeps green above
    // 0.4x blue, sunsets keep blue low, so neither is touched.
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
    if (chroma_scrub != 0) {
        // Opt-in chromatic probe-garbage scrub (`VICTORY_AMBIENT_CHROMA_SCRUB=1`):
        // acid-green (> 2.5x max(r, b)) and electric-cyan (r < 0.35 * min(g, b))
        // spikes left by unbuilt/stale screen probes on thin foliage edges.
        // Daylight, blue sky, coastal/deep water tones, warm sunset/lamp light,
        // and natural foliage bounce stay within these channel ratios.
        if (was.g > 2.5 * max(was.r, was.b) && was.g > 0.02) was = 0.0;
        if (was.r < 0.35 * min(was.g, was.b) && max(was.g, was.b) > 0.02) was = 0.0;
    }
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    float top = max(dot(found, LUMA) * most, 1e-6);
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    // Never under `least` times the estimate (1 without rays; the band's with them).
    float3 now = max(was, found * least);
    light[p] = pack(now);
    if (once > 0.0) {
        // At the places the next keep reads, the share of the light that is
        // the title's own.
        float2 gc = (float2(p) + 0.5) / size * float2(CX, CY);
        uint2 cell = min(uint2(gc), uint2(CX - 1, CY - 1));
        uint2 k = min(uint2((gc - float2(cell)) * 5.0), uint2(4, 4));
        uint2 q = uint2((float2(cell) + (float2(k) + 0.5) / 5.0) * size / float2(CX, CY));
        if (q.x == uint(p.x) && q.y == uint(p.y)) {
            float share = dot(was, LUMA) / max(dot(now, LUMA), 1e-6);
            cells[SHARES + (cell.y * CX + cell.x) * 25 + k.y * 5 + k.x] = float4(share, 1.0, 0.0, 0.0);
        }
    }
}
#endif
"#;

/// The passes' root constants (the `Set` cbuffer of [`SOURCE`]), and the
/// places in them of the band's top and floor (`most`, `least`), of the
/// light held (`hold`, `hold_share`: [`hold`]) and of the volume bound's
/// floor (`air_floor`: [`probes`]). The last three were ported from our tree
/// (2026-11-30), where they were words 14, 15 and 13; upstream's 12 and 13
/// are the chroma scrub and `least`, so they go after them.
const WORDS: usize = 17;
const MOST: usize = 9;
const LEAST: usize = 13;
const HOLD: usize = 14;
const HOLD_SHARE: usize = 15;
const AIR_FLOOR: usize = 16;

/// Bytes of the cells' buffer and of the points' (the cells: their light,
/// the slow mean, where they are, the shares of `once`, then, appended at
/// the end so that the places `crate::mirror` reads stay where they were,
/// the light held and what it was taken with, and their depths a frame ago).
const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 1 + 25 * CELLS + 2 + CELLS) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    /// `None`: it did not compile (the others stand all the same).
    bound: Option<ID3D12PipelineState>,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))?;
        // SAFETY: the root signature is inside the shader; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    let air = pipeline("AIR", s!("clear_air"))?;
    let reflect = pipeline("REFLECT", s!("reflect_light"))?;
    let bound = pipeline("BOUND", s!("bound_light"))
        .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for reflections without the scene's depth"))
        .ok();
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        raise,
        air,
        reflect,
        bound,
        cells: made(CELL_BYTES)?,
        points: made(POINT_BYTES)?,
    })
}

static PASS: OnceLock<Option<Pass>> = OnceLock::new();

fn build() -> Option<Pass> {
    let host = host()?;
    make(&host.device, |bytes| host.uav_buffer(bytes))
        .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
        .ok()
}

/// Whether the passes are made by a thread of ours and left out until they
/// are (`VICTORY_AMBIENT_ASIDE=1`). Made by the list thread that first wants
/// them, the seven creations took the driver as long as the title's own
/// pipelines in a run with an empty cache, tens of seconds; the list threads
/// behind it waited too, the submission they were translating stood at the
/// head of the line, and the present behind it with the title's thread in it
/// past the title's 30 s watchdog.
fn aside() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_ASIDE").is_some_and(|v| v == "1"))
}

fn pass() -> Option<&'static Pass> {
    if !aside() {
        return PASS.get_or_init(build).as_ref();
    }
    static ASKED: std::sync::Once = std::sync::Once::new();
    ASKED.call_once(|| {
        let made = std::thread::Builder::new()
            .name("victory-ambient".into())
            .spawn(|| {
                let began = std::time::Instant::now();
                PASS.get_or_init(build);
                tracing::info!(
                    ms = began.elapsed().as_millis() as u64,
                    "the passes of the stand-in for the indirect light are made"
                );
            });
        if let Err(e) = made {
            tracing::warn!(error = %e, "no thread to make the stand-in for the indirect light");
            let _ = PASS.set(None);
        }
    });
    PASS.get()?.as_ref()
}

/// For the light of a mirror's view ([`crate::mirror`]): what the resolve's
/// stand-in gives a room, to be given to the mirror's view too. The cells
/// (their last one the slow mean of the light the picture sends out) and the
/// points (each colour's light at a place of the picture, in `w`), both
/// buffers in the unordered access state; the share of the estimate and the
/// constant. `None` while the stand-in is off or has kept no frame yet.
pub(crate) fn around() -> Option<(&'static ID3D12Resource, &'static ID3D12Resource, f32, f32)> {
    let (level, constant) = match set() {
        Set::Off => return None,
        Set::Estimate(level) => (level, 0.0),
        Set::Constant(level) => (0.0, level),
    };
    if constant == 0.0 && !KEPT.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let pass = pass()?;
    Some((&pass.cells, &pass.points, level, constant))
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { crate::barstat::rb(list, &[barrier]) };
}

fn parse_neutral(value: &str) -> Option<f32> {
    value.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).map(|v| v.min(2.0))
}

pub(crate) fn neutral_level() -> Option<f32> {
    static LEVEL: OnceLock<Option<f32>> = OnceLock::new();
    *LEVEL.get_or_init(|| parse_neutral(&std::env::var("VICTORY_PROBE_NEUTRAL").unwrap_or_default()))
}

fn neutral_image(role: Role, desc: &D3D12_RESOURCE_DESC) -> bool {
    role == Role::Resolve
        && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT
        && desc.SampleDesc.Count == 1
        && desc.DepthOrArraySize == 1
        && desc.Width > 0 && desc.Width <= u64::from(u32::MAX) && desc.Height > 0
}

/// A default UAV uses mip zero; explicit views must name a 2D R32_UINT
/// mip-zero colour plane so full-resource dispatch bounds are valid.
pub(crate) fn neutral_uav(words: Option<&[u32; 10]>) -> bool {
    words.is_none_or(|d| crate::resource::pc_format(d[0]) == 42 && d[1] == 4 && d[4] == 0 && d[5] == 0)
}

const NEUTRAL_SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=3, b0), DescriptorTable(UAV(u0))"
cbuffer Params : register(b0) { float level; uint width; uint height; };
RWTexture2D<uint> light : register(u0);
uint pack(float3 c) {
    float peak = max(c.r, max(c.g, c.b));
    int exponent = max(-16, int(floor(log2(max(peak, 1e-9))))) + 1;
    float scale = exp2(float(exponent - 9));
    uint3 m = uint3(floor(c / scale + 0.5));
    if (max(m.r, max(m.g, m.b)) > 511) {
        exponent++; scale *= 2; m = uint3(floor(c / scale + 0.5));
    }
    return (uint(exponent + 15) << 27) | m.r | (m.g << 9) | (m.b << 18);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void neutral(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    light[at.xy] = pack(float3(1.0, 0.98, 0.94) * level);
}
"#;

struct NeutralPass {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

fn make_neutral(device: &ID3D12Device) -> windows::core::Result<NeutralPass> {
    let code = crate::host::compile(NEUTRAL_SOURCE, s!("neutral"), s!("cs_5_1"))?;
    // SAFETY: the shader contains its root signature; the code lives through creation.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        Ok(NeutralPass { root, pipeline: device.CreateComputePipelineState(&desc)? })
    }
}

/// Replaces only the diffuse probe UAV, before materials and the UI are composed.
/// Called after a direct nonempty dispatch, even when no matching depth exists.
pub(crate) fn neutral_after(list: &HostList, role: Role, desc: &D3D12_RESOURCE_DESC, image: D3D12_GPU_DESCRIPTOR_HANDLE) -> bool {
    let Some(level) = neutral_level().filter(|_| neutral_image(role, desc)) else { return false };
    // With rays (here only with `VICTORY_AMBIENT_RT`'s band, [`on`]) the
    // band's keep and raise run instead: the traced light is kept, not replaced.
    if crate::pipeline::builder_runs() {
        return false;
    }
    static PASS: OnceLock<Option<NeutralPass>> = OnceLock::new();
    let Some(pass) = PASS.get_or_init(|| {
        make_neutral(&host()?.device)
            .inspect_err(|error| tracing::warn!(%error, "neutral probe replacement unavailable"))
            .ok()
    }) else { return false };
    let words = [level.to_bits(), desc.Width as u32, desc.Height];
    let l = &list.list;
    list.crumbs.op(crate::crumbs::Kind::Ours, 0, crate::crumbs::AMBIENT, 0);
    // SAFETY: the title just wrote this UAV; its heap remains set and its
    // lifetime is held by the title's dispatch. No depth descriptor is bound.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 3, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, image);
        l.SetPipelineState(&pass.pipeline);
        l.Dispatch((desc.Width as u32).div_ceil(8), desc.Height.div_ceil(8), 1);
        uav_barrier(l);
    }
    list.crumbs.after();
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(level, "neutral probe replacement recorded (VICTORY_PROBE_NEUTRAL)"));
    true
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Dispatches of `CS_SpatialFilterAlpha` whose volume the stand-in bounded
/// ([`probes`]), for its line (the first three are said, with this count).
static PROBES_BOUNDED: AtomicU64 = AtomicU64::new(0);

/// Whether the points have been gathered once (by either stand-in): what
/// [`without_depth`] may read of them.
static GATHERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `VICTORY_AMBIENT_SPECULAR_BOUND=1` (off by default): a dispatch of the miss
/// program whose tables hold the rays' image and no depth of the picture is
/// followed all the same, by [`without_depth`].
///
/// Why: in the title's first minutes (the office of the opening, sessions
/// 2026-11-28 00:37 and 00:45) the place of the depth held a 1x1 texture and
/// no table entry was a depth of twice the image's size, so the stand-in ran
/// in no frame for about three minutes: 241 to 570 dispatches every ten
/// seconds left with the sky's light, in a room a hundred times darker. Skin,
/// glasses and eyes mirrored the sky.
fn bound_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_SPECULAR_BOUND").is_some_and(|v| v == "1"))
}

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`].
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    /// The size of the depth (the image's but for [`Role::Miss`]).
    pub(crate) depth_size: [u32; 2],
}

/// For the line every ten seconds: what the stand-in for reflections did.
struct Said {
    /// Dispatches of the miss program it followed, frames they were in,
    /// and those it left as they were: of water, and before a frame's
    /// light was kept (or no tables).
    ran: AtomicU64,
    frames: AtomicU64,
    water: AtomicU64,
    not_ready: AtomicU64,
    /// Those followed without a depth ([`without_depth`]).
    bound: AtomicU64,
    last_frame: AtomicU64,
    /// Bit 0 opaque surfaces, 1 alpha, 2 water, 3 others.
    layers: AtomicU64,
}

static SAID_MISS: Said = Said {
    ran: AtomicU64::new(0),
    frames: AtomicU64::new(0),
    water: AtomicU64::new(0),
    not_ready: AtomicU64::new(0),
    bound: AtomicU64::new(0),
    last_frame: AtomicU64::new(u64::MAX),
    layers: AtomicU64::new(0),
};

/// What came of a dispatch of the miss program, counted for the line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MissNote {
    Ran(u32),
    Water,
    NotReady,
    /// Followed without a depth ([`without_depth`]).
    Bound,
}

/// Counts what came of a dispatch of the miss program; every ten seconds an
/// info line says it, so a run shows that the stand-in ran and where.
pub(crate) fn note_miss(note: MissNote) {
    use AtomicOrdering::Relaxed;
    if specular().is_none() {
        return;
    }
    let s = &SAID_MISS;
    match note {
        MissNote::Ran(layer) => {
            s.ran.fetch_add(1, Relaxed);
            s.layers.fetch_or(1 << layer.min(3), Relaxed);
            let frame = crate::frame::current();
            if s.last_frame.swap(frame, Relaxed) != frame {
                s.frames.fetch_add(1, Relaxed);
            }
        }
        MissNote::Water => {
            s.water.fetch_add(1, Relaxed);
        }
        MissNote::NotReady => {
            s.not_ready.fetch_add(1, Relaxed);
        }
        MissNote::Bound => {
            s.bound.fetch_add(1, Relaxed);
        }
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    let layers = s.layers.swap(0, Relaxed);
    let named: Vec<&str> = [(1, "opaque"), (2, "alpha"), (4, "water"), (8, "other")]
        .iter()
        .filter(|(bit, _)| layers & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let Specular { share, sky } = specular().unwrap_or(Specular { share: 0.0, sky: 0.0 });
    tracing::info!(
        "a stand-in for reflections (VICTORY_AMBIENT_SPECULAR={share},{sky}) in the last {:.0} s: \
         {} frames, {} dispatches of CS_RayMiss followed (surfaces: {}), each by an estimate along \
         the reflected direction put in right after it (before CS_ResolveScreenSpace); {} of water or the alpha layer \
         and {} before a frame's light was kept left as the title had them; {} without a depth among their tables \
         given the light around instead, whatever its direction (VICTORY_AMBIENT_SPECULAR_BOUND=1: now {})",
        now.duration_since(since).as_secs_f32(),
        s.frames.swap(0, Relaxed),
        s.ran.swap(0, Relaxed),
        if named.is_empty() { "none".to_owned() } else { named.join(", ") },
        s.water.swap(0, Relaxed),
        s.not_ready.swap(0, Relaxed),
        s.bound.swap(0, Relaxed),
        if bound_asked() { "on" } else { "off" },
    );
}

/// After a dispatch of the miss program whose tables hold the rays' image
/// (`views.image`) and no depth of the picture, in `list` with the program's
/// view heap set ([`bound_asked`]). No point and no normal can be had, so no
/// reflected direction: every texel takes the light the points gathered
/// around the surface seen there (last frame's, by its place on screen), and
/// the room's slow mean before any were gathered. The screen-space resolve
/// that comes next still writes what it found over it, as after [`after`].
/// Replaces the list's compute root signature and pipeline; false if it
/// recorded nothing (the switch is off, or no frame's light was kept yet).
pub(crate) fn without_depth(list: &HostList, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(Specular { share, sky }) = specular() else {
        return false;
    };
    if !bound_asked() || !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    let Some(bound) = &pass.bound else {
        return false;
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            size = ?views.size,
            share,
            sky,
            "a stand-in for reflections without the scene's depth (VICTORY_AMBIENT_SPECULAR_BOUND=1)"
        );
    });
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let gathered = if GATHERED.load(Ordering::Relaxed) { 1.0f32 } else { 0.0 };
    let mut words = [0u32; 12];
    for (to, v) in words.iter_mut().zip([share, sky, gathered]) {
        *to = v.to_bits();
    }
    let l = &list.list;
    list.crumbs.op(crate::crumbs::Kind::Ours, 0, crate::crumbs::AMBIENT, 0);
    // SAFETY: an open list with the heap of the view set; the title's program
    // has just written the image through this view, so its texture is in the
    // state the view needs; the pass reads no depth (the table is given the
    // image's view, as the keep is: `draw.rs`); buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 12, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.image);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(bound);
        l.Dispatch(views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
        uav_barrier(l);
    }
    list.crumbs.after();
    true
}

/// The words of the two switches ported from our tree (2026-11-30) that
/// [`after`] writes over its own: word 10 (the volume's multiple), [`HOLD`],
/// [`HOLD_SHARE`] and [`AIR_FLOOR`]. Apart from [`after`] so that a test
/// holds them to what makes "unset is upstream" and "off with rays" true.
///
/// - Word 10 is `air` (upstream's `VICTORY_AMBIENT_AIR`) for every role but
///   [`Role::Probes`], which takes `probes`' multiple; [`AIR_FLOOR`] is that
///   floor for the probes and 0 for all else, so the air's bound is
///   upstream's.
/// - The hold ([`Hold`]) only where the diffuse estimate runs (`diffuse`:
///   `VICTORY_AMBIENT=<share>`) and the structure builder does not: with the
///   estimate the resolve places the cells from the scene's depth every frame
///   before the keep reads them, after the miss program has placed them from
///   its own depth, so the cut and daylight rules always compare one depth
///   (without the estimate, `VICTORY_AMBIENT_SPECULAR` alone, only the miss
///   program would place them). Unset, or not so: a share of 0, and the
///   passes hold nothing.
/// - What is held loses to time once a frame, where the frame's light is kept
///   ([`Role::Radiance`]): `left` (the clock, [`hold_left`]) is asked for
///   that role only, and is 1 for the others.
fn extra_words(
    role: Role,
    diffuse: bool,
    builder: bool,
    hold: Option<Hold>,
    probes: Bound,
    air: f32,
    left: impl FnOnce(f32) -> f32,
) -> [(usize, u32); 4] {
    let (kept, share) = match hold {
        Some(h) if diffuse && !builder => (if role == Role::Radiance { left(h.seconds) } else { 1.0 }, h.share),
        _ => (1.0, 0.0),
    };
    let (multiple, floor) = if role == Role::Probes { (probes.multiple, probes.floor) } else { (air, 0.0) };
    [(10, multiple.to_bits()), (HOLD, kept.to_bits()), (HOLD_SHARE, share.to_bits()), (AIR_FLOOR, floor.to_bits())]
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(pass) = pass() else {
        return false;
    };
    // The share of the estimate, and the constant (for reflections: the
    // share of the title's sky kept); the keep runs for either stand-in.
    let (level, constant) = match (role, set(), specular()) {
        (Role::Miss, _, Some(s)) => (s.share, s.sky),
        (Role::Miss, _, None) => return false,
        (Role::Radiance, Set::Off, Some(_)) => (0.0, 0.0),
        (_, Set::Off, _) => return false,
        (_, Set::Estimate(level), _) => (level, 0.0f32),
        (_, Set::Constant(level), _) => (0.0, level),
    };
    let estimate = role == Role::Miss || constant == 0.0;
    if role != Role::Radiance && estimate && !KEPT.load(Ordering::Relaxed) {
        if role == Role::Miss {
            note_miss(MissNote::NotReady);
        }
        return false;
    }
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    if role == Role::Probes && (constant > 0.0 || probes().multiple == 0.0) {
        return false;
    }
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 5 {
            *said += 1;
            tracing::info!(?role, size = ?views.size, level, constant, "a stand-in for the indirect light");
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; WORDS];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    let (least, most) = bounds();
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    words[8] = 0.04f32.to_bits();
    words[MOST] = most.to_bits();
    words[11] = if once() { 1.0f32 } else { 0.0 }.to_bits();
    words[12] = u32::from(chroma_scrub());
    words[LEAST] = least.to_bits();
    let diffuse = matches!(set(), Set::Estimate(_));
    for (at, word) in extra_words(role, diffuse, crate::pipeline::builder_runs(), hold(), probes(), air(), hold_left) {
        words[at] = word;
    }
    if role == Role::Probes {
        let Bound { multiple, floor } = probes();
        let bounded = PROBES_BOUNDED.fetch_add(1, AtomicOrdering::Relaxed) + 1;
        if bounded <= 3 {
            tracing::info!(
                bounded,
                size = ?views.size,
                slices = views.slices,
                multiple,
                floor,
                "a stand-in bounds the see-through layer's light volume after CS_SpatialFilterAlpha (VICTORY_AMBIENT_ALPHA; the first three dispatches)"
            );
        }
    }
    let l = &list.list;
    list.crumbs.op(crate::crumbs::Kind::Ours, 0, crate::crumbs::AMBIENT, 0);
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.depth);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(&pass.mean, 1, 1, 1);
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air | Role::Probes => {
                run(&pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2));
            }
            Role::Resolve => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 45, 1);
                    GATHERED.store(true, Ordering::Relaxed);
                }
                run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            Role::Miss => {
                // The points afresh, from this frame's depth: the diffuse
                // stand-in makes them later in the frame.
                run(&pass.place, 8, 9, 1);
                run(&pass.gather, 20, 45, 1);
                GATHERED.store(true, Ordering::Relaxed);
                run(&pass.reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
        }
    }
    list.crumbs.after();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pass compiles: one that did not would take the stand-in away
    /// at the first frame (and the one without a depth, itself alone).
    #[test]
    fn the_passes_compile() {
        let passes = [
            ("KEEP", s!("keep")),
            ("KEEP", s!("mean")),
            ("PLACE", s!("place")),
            ("GATHER", s!("gather")),
            ("RAISE", s!("raise")),
            ("AIR", s!("clear_air")),
            ("REFLECT", s!("reflect_light")),
            ("BOUND", s!("bound_light")),
        ];
        for (part, entry) in passes {
            let code = crate::host::compile(&format!("#define {part}
{SOURCE}"), entry, s!("cs_5_1"));
            assert!(code.is_ok(), "{part}: {:?}", code.err());
        }
    }

    #[test]
    fn neutral_probe_settings_and_image_scope() {
        for value in ["", "0", "off", "-1", "nan", "inf", "constant:0.3"] {
            assert_eq!(parse_neutral(value), None, "{value}");
        }
        assert_eq!(parse_neutral(" 0.3 "), Some(0.3));
        assert_eq!(parse_neutral("100"), Some(2.0));
        assert!(neutral_uav(None));
        let mut view = [0u32; 10];
        view[0] = 42;
        view[1] = 4;
        assert!(neutral_uav(Some(&view)));
        for (word, value) in [(0, 26), (1, 5), (4, 1), (5, 1)] {
            let mut invalid = view;
            invalid[word] = value;
            assert!(!neutral_uav(Some(&invalid)));
        }
        let image = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT,
            Width: 1280, Height: 720, DepthOrArraySize: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        assert!(neutral_image(Role::Resolve, &image));
        for role in [Role::Radiance, Role::Air, Role::Miss] {
            assert!(!neutral_image(role, &image));
        }
        for bad in [
            D3D12_RESOURCE_DESC { Width: 0, ..image },
            D3D12_RESOURCE_DESC { DepthOrArraySize: 2, ..image },
            D3D12_RESOURCE_DESC { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R11G11B10_FLOAT, ..image },
            D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..image },
        ] {
            assert!(!neutral_image(Role::Resolve, &bad));
        }
    }

    #[test]
    fn neutral_probe_replaces_colour_without_depth_and_preserves_bounds() {
        use crate::indirect::tests::WarpHarness;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_UINT, DXGI_SAMPLE_DESC};

        let mut gpu = WarpHarness::new().expect("a D3D12 WARP adapter");
        let pass = make_neutral(&gpu.device).unwrap();
        let (initial, initial_bytes, _) = gpu.shared_buffer(256);
        let (readback, readback_bytes, _) = gpu.shared_buffer(256);
        // Synthetic RGB9E5: ~0.6 gray, bright gray, saturated RGB and magenta.
        // These catch both accidental luminance caps and colour rejection.
        let gray = (15u32 << 27) | 307 | (307 << 9) | (307 << 18);
        let bright = (19u32 << 27) | 256 | (256 << 9) | (256 << 18);
        let red = (19u32 << 27) | 256;
        let green = (19u32 << 27) | (256 << 9);
        let blue = (19u32 << 27) | (256 << 18);
        let magenta = red | blue;
        let sentinel = 0xdeadbeef;
        // SAFETY: live mapped buffers and D3D12 objects, all kept until the
        // submitted command list completes. No depth descriptor exists here.
        unsafe {
            std::ptr::copy_nonoverlapping([0, gray, bright, red, green, blue, magenta, sentinel].as_ptr(), initial_bytes.cast(), 8);
            let mut texture = None;
            gpu.device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: 8, Height: 1, DepthOrArraySize: 1, MipLevels: 1,
                    Format: DXGI_FORMAT_R32_UINT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_DEST, None, &mut texture,
            ).unwrap();
            let texture: ID3D12Resource = texture.unwrap();
            let heap: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(
                &D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default()
                },
            ).unwrap();
            gpu.device.CreateUnorderedAccessView(
                &texture, None::<&ID3D12Resource>, None, heap.GetCPUDescriptorHandleForHeapStart(),
            );
            let placed = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(r),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R32_UINT, Width: 8, Height: 1, Depth: 1, RowPitch: 256,
                        },
                    },
                },
            };
            let image = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let l = &gpu.list;
            l.CopyTextureRegion(&image, 0, 0, 0, &placed(&initial), None);
            crate::barstat::rb(l, &[crate::host::transition(&texture, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            l.SetDescriptorHeaps(&[Some(heap.clone())]);
            l.SetComputeRootSignature(&pass.root);
            let mut words = [0u32; 3];
            words[0] = 0.3f32.to_bits();
            words[1] = 7;
            words[2] = 1;
            l.SetComputeRoot32BitConstants(0, 3, words.as_ptr().cast(), 0);
            l.SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
            l.SetPipelineState(&pass.pipeline);
            l.Dispatch(1, 1, 1);
            crate::barstat::rb(l, &[crate::host::transition(&texture, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            l.CopyTextureRegion(&placed(&readback), 0, 0, 0, &image, None);
            gpu.submit_and_wait();
            let pixels = std::slice::from_raw_parts(readback_bytes.cast::<u32>(), 8);
            let rgb = |v: u32| {
                let scale = 2.0f32.powi((v >> 27) as i32 - 24);
                [v & 511, (v >> 9) & 511, (v >> 18) & 511].map(|n| n as f32 * scale)
            };
            let neutral = |pixel| {
                for (value, wanted) in rgb(pixel).iter().zip([0.3, 0.294, 0.282]) {
                    assert!((value - wanted).abs() < 0.002, "neutral ambient {:?}", rgb(pixel));
                }
            };
            for pixel in &pixels[..7] { neutral(*pixel); }
            assert_eq!(pixels[7], sentinel, "pixels outside the declared size stay intact");
            eprintln!("depth-free ambient readback: {:?}", rgb(pixels[0]));
        }
    }

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn specular_settings() {
        assert_eq!(parse_specular(""), None);
        assert_eq!(parse_specular("0"), None);
        assert_eq!(parse_specular("off"), None);
        assert_eq!(parse_specular("1"), Some(Specular { share: 1.0, sky: 0.0 }));
        assert_eq!(parse_specular("0.6, 0.25"), Some(Specular { share: 0.6, sky: 0.25 }));
        assert_eq!(parse_specular("0.6,7"), Some(Specular { share: 0.6, sky: 1.0 }));
        assert_eq!(parse_specular("0.6,x"), Some(Specular { share: 0.6, sky: 0.0 }));
    }

    #[test]
    fn the_band_with_rays() {
        assert_eq!(parse_band("0.7,1.5"), Some(Band { least: 0.7, most: 1.5 }));
        assert_eq!(parse_band(" 1 , 1 "), Some(Band { least: 1.0, most: 1.0 }));
        // The top is never under the floor; a missing top is four times.
        assert_eq!(parse_band("2,1"), Some(Band { least: 2.0, most: 2.0 }));
        assert_eq!(parse_band("0.7"), Some(Band { least: 0.7, most: 4.0 }));
        assert_eq!(parse_band("0,0"), Some(Band { least: 0.0, most: 1e-3 }));
        assert_eq!(parse_band(""), None);
        assert_eq!(parse_band("x,1"), None);
        assert_eq!(parse_band("-1,1"), None);
        let band = parse_band("0.7,1.5");
        // With rays, the band's; without (or no band), the old bounds.
        assert_eq!(bounds_of(band, true), (0.7, 1.5));
        assert_eq!(bounds_of(band, false), (1.0, 4.0));
        assert_eq!(bounds_of(None, true), (1.0, 4.0));
        assert_eq!(bounds_of(None, false), (1.0, 4.0));
    }

    /// Without rays every role as before; with them only the diffuse
    /// light's keep and raise, and only with the band and the estimate on:
    /// the title's reflections and air stay its own.
    #[test]
    fn what_runs_with_rays() {
        let all = [Role::Resolve, Role::Radiance, Role::Air, Role::Miss, Role::Probes];
        for role in all {
            for estimate in [false, true] {
                assert!(runs(role, true, estimate, false, false), "{role:?} without rays");
                assert!(!runs(role, false, estimate, false, false), "{role:?} not set");
                assert!(!runs(role, true, estimate, true, false), "{role:?} with rays, no band");
            }
            // A constant or the reflections' stand-in alone: no band with rays.
            assert!(!runs(role, true, false, true, true), "{role:?} with rays and band, no estimate");
        }
        assert!(runs(Role::Resolve, true, true, true, true));
        assert!(runs(Role::Radiance, true, true, true, true));
        assert!(!runs(Role::Air, true, true, true, true));
        assert!(!runs(Role::Miss, true, true, true, true));
        // The probes' bound (`VICTORY_AMBIENT_ALPHA`) is for frames without rays only.
        assert!(!runs(Role::Probes, true, true, true, true));
    }

    /// The probes' role is asked for only with `VICTORY_AMBIENT_ALPHA` above
    /// 0 ([`asked`]), so unset it never reaches `draw.rs`'s table lookups;
    /// the other roles are not touched by it.
    #[test]
    fn the_probes_only_when_asked() {
        assert!(!asked(Role::Probes, 0.0));
        assert!(asked(Role::Probes, 10.0));
        for role in [Role::Resolve, Role::Radiance, Role::Air, Role::Miss] {
            assert!(asked(role, 0.0), "{role:?}");
            assert!(asked(role, 10.0), "{role:?}");
        }
    }

    /// What [`after`] writes for the two switches ([`extra_words`]): the air
    /// keeps upstream's bound and no floor, the probes take theirs, the hold
    /// only with the estimate and without the builder, and the clock only on
    /// the keep.
    #[test]
    fn the_extra_words() {
        let at = |words: [(usize, u32); 4], i: usize| {
            f32::from_bits(words.iter().find(|(w, _)| *w == i).expect("the word").1)
        };
        let hold = Some(Hold { seconds: 45.0, share: 0.7 });
        let probes = Bound { multiple: 10.0, floor: 0.02 };
        let all = [Role::Resolve, Role::Radiance, Role::Air, Role::Miss, Role::Probes];
        for role in all {
            // Unset: upstream's air in word 10, nothing held, no floor; the clock not asked.
            let unset = extra_words(role, true, false, None, Bound { multiple: 0.0, floor: 0.0 }, 3.0, |_| panic!("the clock"));
            if role != Role::Probes {
                assert_eq!(at(unset, 10), 3.0, "{role:?}");
            }
            assert_eq!((at(unset, HOLD), at(unset, HOLD_SHARE), at(unset, AIR_FLOOR)), (1.0, 0.0, 0.0), "{role:?}");
            // With the builder, or without the estimate: nothing held, the clock not asked.
            for (diffuse, builder) in [(true, true), (false, false), (false, true)] {
                let w = extra_words(role, diffuse, builder, hold, probes, 3.0, |_| panic!("the clock"));
                assert_eq!((at(w, HOLD), at(w, HOLD_SHARE)), (1.0, 0.0), "{role:?} {diffuse} {builder}");
            }
            // Held: the clock on the keep only.
            let mut calls = 0;
            let w = extra_words(role, true, false, hold, probes, 3.0, |s| {
                calls += 1;
                assert_eq!(s, 45.0);
                0.5
            });
            assert_eq!(calls, usize::from(role == Role::Radiance), "{role:?}");
            let left = if role == Role::Radiance { 0.5 } else { 1.0 };
            assert_eq!((at(w, HOLD), at(w, HOLD_SHARE)), (left, 0.7), "{role:?}");
            // The volume's bound: the probes' for the probes, upstream's air (no floor) else.
            let (multiple, floor) = if role == Role::Probes { (10.0, 0.02) } else { (3.0, 0.0) };
            assert_eq!((at(w, 10), at(w, AIR_FLOOR)), (multiple, floor), "{role:?}");
        }
    }

    /// The root signature, the cbuffer and the words written agree, and the
    /// band's top and floor go where the cbuffer has `most` and `least`.
    #[test]
    fn the_constants_agree() {
        assert!(SOURCE.contains(&format!("RootConstants(num32BitConstants={WORDS}, b0)")));
        let start = SOURCE.find("cbuffer Set").expect("the cbuffer");
        let block = &SOURCE[start..start + SOURCE[start..].find("};").expect("its end")];
        let block = &block[block.find('{').expect("its start") + 1..];
        let names: Vec<&str> =
            block.split(';').map(str::trim).filter(|d| !d.is_empty()).map(|d| d.rsplit(' ').next().unwrap_or(d)).collect();
        assert_eq!(names.len(), WORDS, "{names:?}");
        assert_eq!((names[MOST], names[LEAST]), ("most", "least"), "{names:?}");
        assert_eq!(
            (names[HOLD], names[HOLD_SHARE], names[AIR_FLOOR]),
            ("hold", "hold_share", "air_floor"),
            "{names:?}"
        );
        // The cells held go after those `crate::mirror` reads.
        assert!(SOURCE.contains("#define HELD (SHARES + 25 * CELLS)"));
        assert_eq!(CELL_BYTES, ((2 * CELLS + 1 + 25 * CELLS) + 2 + CELLS) * 16);
    }

    /// `VICTORY_AMBIENT_HOLD` (ported from our tree, 2026-11-30).
    #[test]
    fn hold_settings() {
        assert_eq!(parse_hold(""), None);
        assert_eq!(parse_hold("0"), None);
        assert_eq!(parse_hold("-3"), None);
        assert_eq!(parse_hold("x"), None);
        assert_eq!(parse_hold("45"), Some(Hold { seconds: 45.0, share: 0.7 }));
        assert_eq!(parse_hold(" 20 , 0.5 "), Some(Hold { seconds: 20.0, share: 0.5 }));
        assert_eq!(parse_hold("20,0"), Some(Hold { seconds: 20.0, share: 0.7 }));
        assert_eq!(parse_hold("20,9"), Some(Hold { seconds: 20.0, share: 4.0 }));
        // A third after its seconds, by the clock; a pause counts for half a second.
        assert!((left_after(45.0, 45.0) - (-0.5f32 / 45.0).exp()).abs() < 1e-6);
        assert!((left_after(0.033, 45.0).powf(45.0 / 0.033) - (-1.0f32).exp()).abs() < 1e-3);
        assert_eq!(left_after(0.0, 45.0), 1.0);
        assert_eq!(left_after(-1.0, 45.0), 1.0);
    }

    /// `VICTORY_AMBIENT_ALPHA` (ported from our tree, 2026-11-30): unset is
    /// no bound, so the probes' volume stays the title's.
    #[test]
    fn alpha_settings() {
        let bound = |multiple, floor| Bound { multiple, floor };
        assert_eq!(parse_bound("", 0.0), bound(0.0, 0.0));
        assert_eq!(parse_bound("off", 0.0), bound(0.0, 0.0));
        assert_eq!(parse_bound("10", 0.0), bound(10.0, 0.0));
        assert_eq!(parse_bound("10, 0.02", 0.0), bound(10.0, 0.02));
        assert_eq!(parse_bound("-1,-1", 0.0), bound(0.0, 0.0));
        assert_eq!(parse_bound("nan,inf", 0.0), bound(0.0, 0.0));
    }

    #[test]
    fn roles_by_name() {
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role(b"..CS_CacheScreenSpaceRadiance_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef"), Some(Role::Air));
        // The see-through layer's filter, and not the other filters of the probes.
        assert_eq!(role(b"indirect_light_probes:CS_SpatialFilterAlpha_1a2b3c4d_Wrapped"), Some(Role::Probes));
        assert_eq!(role(b"indirect_light_probes:CS_VarianceFilterAlpha_1a2b3c4d"), None);
        assert_eq!(role(b"indirect_light_probes:CS_IrradianceCache_SpatialFilter_1a2b3c4d"), None);
        assert_eq!(role(b"sr_denoising:CS_SpatialFilter_1a2b3c4d"), None);
        assert_eq!(role(b"CS_TemporalResolve"), None);
        assert_eq!(role(b"..CS_RayMiss_de6b91a6_Wrapped.."), Some(Role::Miss));
        assert_eq!(role(b"..CS_RayMiss_Volumetrics_3c5d8c00_Wrapped.."), None);
        assert_eq!(role(b"..CS_ScreenProbe_RayMiss_80a88544_Wrapped.."), None);
    }

    /// The keep and raise as they act on the light, frame after frame, for
    /// surfaces that send out `a` of the light they get and the title's own
    /// light `title` on each (`VICTORY_AMBIENT_ONCE`'s model): the light it
    /// settles at on each surface.
    fn settle(level: f32, a: f32, title: &[f32], once: bool) -> Vec<f32> {
        let mut light = title.to_vec();
        let mut share = vec![1.0f32; title.len()];
        for _ in 0..500 {
            // Keep: what the surfaces sent out (the frame before), counted by
            // the share of the title's own light there with `once`.
            let sent: f32 = light
                .iter()
                .zip(&share)
                .map(|(l, s)| a * l * if once { *s } else { 1.0 })
                .sum::<f32>()
                / title.len() as f32;
            // Raise: never below the title's own light.
            for (i, t) in title.iter().enumerate() {
                light[i] = t.max(level * sent);
                share[i] = t / light[i].max(1e-6);
            }
        }
        light
    }

    /// Without it the stand-in's own light comes back to it: a lit wall and a
    /// dark one settle at `level a t / 2 / (1 - level a / 2)` on the dark one,
    /// a third more than one bounce at walls that send out 0.6, three
    /// quarters more at 0.9. With it, one bounce of the title's light.
    #[test]
    fn once_is_one_bounce_of_the_titles_light() {
        for a in [0.6f32, 0.9] {
            let one_bounce = 0.8 * a * 1.0 / 2.0;
            let fed = settle(0.8, a, &[1.0, 0.0], false)[1];
            let once = settle(0.8, a, &[1.0, 0.0], true)[1];
            assert!(
                (fed - one_bounce / (1.0 - 0.8 * a / 2.0)).abs() < 1e-4,
                "a={a}: fed back {fed}"
            );
            assert!((once - one_bounce).abs() < 1e-4, "a={a}: once {once}");
            assert!(fed > 1.3 * once);
        }
        // Where the title's light is above the estimate nothing changes.
        assert_eq!(settle(0.8, 0.6, &[1.0, 1.0], true), vec![1.0, 1.0]);
    }

    /// A single NaN, Inf, or negative channel is scrubbed without zeroing
    /// the remaining valid channels.
    #[test]
    fn scrub_channel_keeps_valid_channels() {
        let scrub = |v: [f32; 3]| -> [f32; 3] {
            v.map(|c| if c.is_nan() || c.is_infinite() { 0.0 } else { c.max(0.0) })
        };
        assert_eq!(scrub([f32::NAN, 0.4, 0.8]), [0.0, 0.4, 0.8]);
        assert_eq!(scrub([0.3, f32::INFINITY, 0.7]), [0.3, 0.0, 0.7]);
        assert_eq!(scrub([0.2, -0.5, 0.9]), [0.2, 0.0, 0.9]);
    }

    /// The passes compile with the system's compiler and the host takes them.
    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        make(&host.device, |bytes| host.uav_buffer(bytes)).expect("the passes");
    }

    /// The light held (`VICTORY_AMBIENT_HOLD`) and the volume bound's floor
    /// (`VICTORY_AMBIENT_ALPHA`), run on the software adapter: the keep's
    /// mean holds the brightest picture's light, keeps it when the picture
    /// goes dark, lets time take it, drops it on a cut and cuts daylight
    /// taken indoors; the raise gives a dark picture the share of it; the
    /// air's pass bounds a volume by its multiple, never under the floor,
    /// and by the light held. With a share of 0 nothing of it is written or
    /// read. Ported from our tree (2026-11-30), where the same rules were
    /// checked on the card through `record()`; upstream's `after()` records
    /// in place, so the passes are dispatched here as it dispatches them.
    #[test]
    fn the_light_held_and_the_probes_bound_on_warp() {
        use crate::host::transition;
        use crate::indirect::tests::WarpHarness;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_SAMPLE_DESC,
        };

        fn run(gpu: &mut WarpHarness, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
            record(&gpu.list);
            gpu.submit_and_wait();
        }

        let Some(mut gpu) = WarpHarness::new() else {
            eprintln!("no D3D12 WARP device; skipped");
            return;
        };
        let pass = make(&gpu.device, |bytes| Some(gpu.default_uav(bytes))).expect("the passes");
        // The cells and points as the passes read them, mapped here.
        let (_cells, cells_at, cells_gpu) = gpu.shared_buffer(CELL_BYTES);
        let (_points, points_at, points_gpu) = gpu.shared_buffer(POINT_BYTES);
        let (zeros, zeros_at, _) = gpu.shared_buffer(512);
        let (depth_src, depth_at, _) = gpu.shared_buffer(512);
        let (volume_src, volume_at, _) = gpu.shared_buffer(512);
        let (back, back_at, _) = gpu.shared_buffer(512);
        let held = 2 * CELLS + 1 + 25 * CELLS;
        let depths = held + 2;
        // SAFETY: mapped buffers of the sizes asked for.
        unsafe {
            std::ptr::write_bytes(cells_at, 0, CELL_BYTES as usize);
            std::ptr::write_bytes(points_at, 0, POINT_BYTES as usize);
            std::ptr::write_bytes(zeros_at, 0, 512);
            for i in 0..128 {
                // The depth: 0.1, a point a metre away (`near` 0.1). The
                // volume: 10 in every channel.
                depth_at.cast::<f32>().add(i).write(0.1);
                volume_at.cast::<f32>().add(i).write(10.0);
            }
        }
        let cell = |i: u64| -> *mut [f32; 4] {
            assert!(i < CELL_BYTES / 16);
            // SAFETY: inside the mapped cells (checked above).
            unsafe { cells_at.cast::<[f32; 4]>().add(i as usize) }
        };
        // SAFETY (both): a cell of the mapped buffer, read or written while
        // no list is on the adapter.
        let get = |i: u64| unsafe { cell(i).read() };
        let put = |i: u64, v: [f32; 4]| unsafe { cell(i).write(v) };
        // Every cell sends out `light` and lies `z` metres away.
        let picture = |light: f32, z: f32| {
            for i in 0..CELLS {
                put(i, [light, light, light, 1.0]);
                put(CELLS + 1 + i, [0.0, 0.0, z, z * z]);
            }
        };
        let texture = |dimension, width: u64, depth: u16, format: DXGI_FORMAT| -> ID3D12Resource {
            let mut made: Option<ID3D12Resource> = None;
            let flags = if format == DXGI_FORMAT_R32_FLOAT {
                D3D12_RESOURCE_FLAG_NONE
            } else {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            };
            // SAFETY: plain creation of a small texture.
            unsafe {
                gpu.device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: dimension,
                        Width: width,
                        Height: 1,
                        DepthOrArraySize: depth,
                        MipLevels: 1,
                        Format: format,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Flags: flags,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut made,
                )
            }
            .expect("a texture");
            made.expect("a texture")
        };
        let depth = texture(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 8, 1, DXGI_FORMAT_R32_FLOAT);
        let light = texture(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 8, 1, DXGI_FORMAT_R32_UINT);
        let volume = texture(D3D12_RESOURCE_DIMENSION_TEXTURE3D, 4, 2, DXGI_FORMAT_R32G32B32A32_FLOAT);
        // SAFETY: plain heap creation; views of live textures in its slots.
        let (heap, step) = unsafe {
            let heap: ID3D12DescriptorHeap = gpu
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 3,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .expect("a heap");
            let step = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + i * step };
            gpu.device.CreateShaderResourceView(&depth, None, cpu(0));
            gpu.device.CreateUnorderedAccessView(&light, None::<&ID3D12Resource>, None, cpu(1));
            gpu.device.CreateUnorderedAccessView(&volume, None::<&ID3D12Resource>, None, cpu(2));
            (heap, step)
        };
        let slot = |i: u64| D3D12_GPU_DESCRIPTOR_HANDLE {
            // SAFETY: a live shader-visible heap.
            ptr: unsafe { heap.GetGPUDescriptorHandleForHeapStart() }.ptr + i * step as u64,
        };
        let placed = |r: &ID3D12Resource, format: DXGI_FORMAT, width: u32, depth: u32| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: the interface pointer is copied without a reference; `r` outlives the copy.
            pResource: unsafe { std::mem::transmute_copy(r) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: width, Height: 1, Depth: depth, RowPitch: 256 },
                },
            },
        };
        let whole = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(r) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let (copy_to, copy_from, written, read) = (
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        // SAFETY: an open list; the depth texture in the copy state it was made in.
        run(&mut gpu, |l| unsafe {
            l.CopyTextureRegion(&whole(&depth), 0, 0, 0, &placed(&depth_src, DXGI_FORMAT_R32_FLOAT, 8, 1), None);
            crate::barstat::rb(l, &[transition(&depth, copy_to, read)]);
        });
        // The words as `after` writes them: the share of the estimate 1, no
        // creases, a picture of 8x1, the slow mean following at once.
        let words = |share: f32, hold: f32, air: f32, floor: f32| -> [u32; WORDS] {
            let mut w = [0u32; WORDS];
            let floats =
                [(0, 1.0f32), (3, 0.6), (4, 0.1), (5, 0.45), (8, 1.0), (MOST, 4.0), (10, air), (LEAST, 1.0)];
            for (at, v) in floats.into_iter().chain([(HOLD, hold), (HOLD_SHARE, share), (AIR_FLOOR, floor)]) {
                w[at] = v.to_bits();
            }
            w[6] = 8;
            w[7] = 1;
            w
        };
        // SAFETY (all three): an open list with the passes' root signature
        // and these views; textures in the states their uses need, and back
        // in the copy state after.
        let bind = |l: &ID3D12GraphicsCommandList, w: &[u32; WORDS], image: u64| unsafe {
            l.SetDescriptorHeaps(&[Some(heap.clone())]);
            l.SetComputeRootSignature(&pass.root);
            l.SetComputeRoot32BitConstants(0, WORDS as u32, w.as_ptr().cast(), 0);
            l.SetComputeRootDescriptorTable(1, slot(0));
            l.SetComputeRootDescriptorTable(2, slot(image));
            l.SetComputeRootUnorderedAccessView(3, cells_gpu);
            l.SetComputeRootUnorderedAccessView(4, points_gpu);
        };
        let mean = |gpu: &mut WarpHarness, w: [u32; WORDS]| {
            run(gpu, |l| unsafe {
                bind(l, &w, 1);
                l.SetPipelineState(&pass.mean);
                l.Dispatch(1, 1, 1);
            });
        };
        // The light the raise leaves at the first texel, from no light of the
        // title's and no points around (only the mean and what is held).
        let raise = |gpu: &mut WarpHarness, w: [u32; WORDS]| -> f32 {
            run(gpu, |l| unsafe {
                l.CopyTextureRegion(&whole(&light), 0, 0, 0, &placed(&zeros, DXGI_FORMAT_R32_UINT, 8, 1), None);
                crate::barstat::rb(l, &[transition(&light, copy_to, written)]);
                bind(l, &w, 1);
                l.SetPipelineState(&pass.raise);
                l.Dispatch(1, 1, 1);
                crate::barstat::rb(l, &[transition(&light, written, copy_from)]);
                l.CopyTextureRegion(&placed(&back, DXGI_FORMAT_R32_UINT, 8, 1), 0, 0, 0, &whole(&light), None);
                crate::barstat::rb(l, &[transition(&light, copy_from, copy_to)]);
            });
            // SAFETY: the mapped read-back, filled by the list above.
            let [r, g, b] = unpack_rgb9e5(unsafe { back_at.cast::<u32>().read() });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        // The first texel of the volume after the air's pass.
        let air = |gpu: &mut WarpHarness, w: [u32; WORDS]| -> f32 {
            run(gpu, |l| unsafe {
                l.CopyTextureRegion(&whole(&volume), 0, 0, 0, &placed(&volume_src, DXGI_FORMAT_R32G32B32A32_FLOAT, 4, 2), None);
                crate::barstat::rb(l, &[transition(&volume, copy_to, written)]);
                bind(l, &w, 2);
                l.SetPipelineState(&pass.air);
                l.Dispatch(1, 1, 1);
                crate::barstat::rb(l, &[transition(&volume, written, copy_from)]);
                l.CopyTextureRegion(
                    &placed(&back, DXGI_FORMAT_R32G32B32A32_FLOAT, 4, 2),
                    0,
                    0,
                    0,
                    &whole(&volume),
                    None,
                );
                crate::barstat::rb(l, &[transition(&volume, copy_from, copy_to)]);
            });
            // SAFETY: the mapped read-back, filled by the list above.
            unsafe { back_at.cast::<f32>().read() }
        };
        let near = |a: f32, b: f32| (a - b).abs() <= 0.02 * b.abs() + 1e-4;

        // No hold (a share of 0, as when the switch is unset): the cells
        // behind the shares are neither written nor read, and a dark picture
        // is dark.
        picture(2.0, 2.0);
        mean(&mut gpu, words(0.0, 1.0, 0.0, 0.0));
        assert_eq!((get(held), get(held + 1), get(depths)), ([0.0; 4], [0.0; 4], [0.0; 4]), "nothing held");
        picture(0.0, 2.0);
        mean(&mut gpu, words(0.0, 1.0, 0.0, 0.0));
        let dark = raise(&mut gpu, words(0.0, 1.0, 0.0, 0.0));
        assert!(dark < 1e-4, "dark, no hold: {dark}");

        // Held: a lit picture (a wall two metres away), then a dark one of
        // the same place; the raise gives it the share of what was held.
        picture(2.0, 2.0);
        mean(&mut gpu, words(0.7, 1.0, 0.0, 0.0));
        assert!(near(get(held)[0], 2.0) && get(held)[3] == 1.0, "held while lit: {:?}", get(held));
        assert_eq!(get(depths)[0], 2.0, "the depths a frame ago");
        picture(0.0, 2.0);
        mean(&mut gpu, words(0.7, 1.0, 0.0, 0.0));
        assert!(near(get(held)[0], 2.0), "kept while dark: {:?}", get(held));
        let kept = raise(&mut gpu, words(0.7, 1.0, 0.0, 0.0));
        assert!(near(kept, 1.4), "the share of what is held: {kept}");
        // The same cells without the share: the raise reads nothing held.
        let unread = raise(&mut gpu, words(0.0, 1.0, 0.0, 0.0));
        assert!(unread < 1e-4, "held but no share: {unread}");
        // Time takes it: half of it left a frame on.
        mean(&mut gpu, words(0.7, 0.5, 0.0, 0.0));
        assert!(near(get(held)[0], 1.0), "half left: {:?}", get(held));
        // A cut (everything half a metre away): nothing of it is held.
        picture(0.0, 0.5);
        mean(&mut gpu, words(0.7, 1.0, 0.0, 0.0));
        assert_eq!(get(held)[0], 0.0, "after a cut: {:?}", get(held));
        let cut = raise(&mut gpu, words(0.7, 1.0, 0.0, 0.0));
        assert!(cut < 1e-4, "after a cut: {cut}");
        // Daylight taken out of doors (everything 210 m away), then a room
        // (190 m: not a cut, but nothing far): it goes faster than time
        // alone takes it.
        for i in 0..CELLS {
            put(depths + i, [0.0; 4]);
        }
        picture(2.0, 210.0);
        mean(&mut gpu, words(0.7, 1.0, 0.0, 0.0));
        assert!(near(get(held)[0], 2.0) && near(get(held + 1)[0], 1.0), "taken out of doors: {:?}", get(held));
        picture(0.0, 190.0);
        mean(&mut gpu, words(0.7, 1.0, 0.0, 0.0));
        assert!(near(get(held)[0], 1.7), "daylight indoors: {:?}", get(held));

        // The volume (10 in every channel) bounded by 10 times the light
        // around (the slow mean 0.01; no points: nothing seen there).
        put(CELLS, [0.01, 0.01, 0.01, 1.0]);
        put(held, [1.0, 1.0, 1.0, 1.0]);
        let bounded = air(&mut gpu, words(0.0, 1.0, 10.0, 0.0));
        assert!(near(bounded, 0.1), "bounded: {bounded}");
        // Never under the floor (`VICTORY_AMBIENT_ALPHA=10,0.5`).
        let floored = air(&mut gpu, words(0.0, 1.0, 10.0, 0.5));
        assert!(near(floored, 0.5), "the floor: {floored}");
        // The light held counts as the light around (0.7 of 1).
        let with_held = air(&mut gpu, words(0.7, 1.0, 10.0, 0.0));
        assert!(near(with_held, 7.0), "with the light held: {with_held}");
        // Under the bound: left as it was.
        let under = air(&mut gpu, words(0.0, 1.0, 10.0, 20.0));
        assert_eq!(under, 10.0, "under the bound");
    }

    fn pack_rgb9e5(c: [f32; 3]) -> u32 {
        let c = c.map(|v| v.clamp(0.0, 65408.0));
        let top = c[0].max(c[1]).max(c[2]);
        let mut e = (top.max(1e-9).log2().floor() as i32 + 16).clamp(0, 31);
        let mut scale = ((24 - e) as f32).exp2();
        if top * scale >= 511.5 {
            e = (e + 1).min(31);
            scale = ((24 - e) as f32).exp2();
        }
        let m = c.map(|v| ((v * scale + 0.5) as u32).min(511));
        m[0] | (m[1] << 9) | (m[2] << 18) | ((e as u32) << 27)
    }

    fn unpack_rgb9e5(v: u32) -> [f32; 3] {
        let scale = (((v >> 27) as f32) - 24.0).exp2();
        [
            (v & 511) as f32 * scale,
            ((v >> 9) & 511) as f32 * scale,
            ((v >> 18) & 511) as f32 * scale,
        ]
    }

    #[test]
    fn chroma_scrub_is_opt_in() {
        use std::ffi::OsStr;
        let s = OsStr::new;
        assert!(!chroma_scrub_for(None));
        assert!(!chroma_scrub_for(Some(s(""))));
        assert!(!chroma_scrub_for(Some(s("0"))));
        assert!(!chroma_scrub_for(Some(s("off"))));
        assert!(chroma_scrub_for(Some(s("1"))));
    }

    /// Runs the compiled `RAISE` compute shader on D3D12 hardware and WARP in
    /// both default (scrub off) and opt-in (`VICTORY_AMBIENT_CHROMA_SCRUB=1`)
    /// modes, proving:
    /// - default mode keeps existing magenta/violet probe filtering verbatim
    ///   while leaving acid-green/electric-cyan untouched;
    /// - opt-in mode additionally scrubs acid-green and electric-cyan spikes;
    /// - neutral daylight, blue sky, coastal/deep water tones, warm sunset/lamp
    ///   lighting, and natural/deep foliage bounce are preserved in both modes.
    #[test]
    fn raise_opt_in_chroma_scrub_filters_spikes_and_preserves_scene_tones_on_hardware_and_warp() {
        use crate::host::transition;
        use crate::indirect::tests::WarpHarness;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_SAMPLE_DESC,
        };
        use windows::core::Interface;

        let debug = cfg!(feature = "diagnostics") && crate::switch::on("VICTORY_D3D12_DEBUG");
        if debug {
            let _ = host();
        }

        // Spatial estimate `found` is uniform (0.2, 0.2, 0.2), `most = 4.0`,
        // so `top = 0.8`. Every input below has luminance < 0.75 so the
        // luminance cap alone would NOT reject any of them.
        // Columns: (name, input rgb, scrubbed_when_off, scrubbed_when_on).
        let inputs: [(&str, [f32; 3], bool, bool); 12] = [
            ("magenta_garbage", [0.70, 0.05, 0.70], true, true),
            ("violet_garbage", [0.10, 0.10, 0.80], true, true),
            ("acid_green_garbage", [0.05, 0.70, 0.05], false, true),
            ("electric_cyan_garbage", [0.02, 0.60, 0.70], false, true),
            ("neutral_daylight", [0.55, 0.54, 0.52], false, false),
            ("blue_sky", [0.25, 0.42, 0.75], false, false),
            ("coastal_water", [0.22, 0.48, 0.56], false, false),
            ("deep_water", [0.16, 0.36, 0.58], false, false),
            ("warm_sunset", [0.75, 0.45, 0.22], false, false),
            ("warm_lamp", [0.78, 0.52, 0.28], false, false),
            ("natural_foliage_bounce", [0.28, 0.52, 0.24], false, false),
            ("deep_foliage_bounce", [0.24, 0.56, 0.22], false, false),
        ];

        let mut ran = 0;
        for (label, software) in [("hardware", false), ("warp", true)] {
            let Some(mut harness) = WarpHarness::on(software) else {
                eprintln!("no {label} D3D12 device; skipped");
                continue;
            };
            let pass = make(&harness.device, |bytes| Some(harness.default_uav(bytes)))
                .expect("ambient passes build");

            // SAFETY: plain D3D12 resource/descriptor creation and mapped buffers.
            unsafe {
                if let Ok(queue) = harness.device.cast::<ID3D12InfoQueue>() {
                    queue.ClearStoredMessages();
                }
                let make_buf = |heap_type, width, state| -> ID3D12Resource {
                    let mut res: Option<ID3D12Resource> = None;
                    harness
                        .device
                        .CreateCommittedResource(
                            &D3D12_HEAP_PROPERTIES {
                                Type: heap_type,
                                ..Default::default()
                            },
                            D3D12_HEAP_FLAG_NONE,
                            &D3D12_RESOURCE_DESC {
                                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                                Width: width,
                                Height: 1,
                                DepthOrArraySize: 1,
                                MipLevels: 1,
                                SampleDesc: DXGI_SAMPLE_DESC {
                                    Count: 1,
                                    Quality: 0,
                                },
                                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                                ..Default::default()
                            },
                            state,
                            None,
                            &mut res,
                        )
                        .unwrap();
                    res.unwrap()
                };
                let make_tex = |format, flags| -> ID3D12Resource {
                    let mut res: Option<ID3D12Resource> = None;
                    harness
                        .device
                        .CreateCommittedResource(
                            &D3D12_HEAP_PROPERTIES {
                                Type: D3D12_HEAP_TYPE_DEFAULT,
                                ..Default::default()
                            },
                            D3D12_HEAP_FLAG_NONE,
                            &D3D12_RESOURCE_DESC {
                                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                                Width: 12,
                                Height: 1,
                                DepthOrArraySize: 1,
                                MipLevels: 1,
                                Format: format,
                                SampleDesc: DXGI_SAMPLE_DESC {
                                    Count: 1,
                                    Quality: 0,
                                },
                                Flags: flags,
                                ..Default::default()
                            },
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            None,
                            &mut res,
                        )
                        .unwrap();
                    res.unwrap()
                };

                let light = make_tex(
                    DXGI_FORMAT_R32_UINT,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                );
                let depth = make_tex(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
                let up_light = make_buf(
                    D3D12_HEAP_TYPE_UPLOAD,
                    256,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let up_depth = make_buf(
                    D3D12_HEAP_TYPE_UPLOAD,
                    256,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let up_cells = make_buf(
                    D3D12_HEAP_TYPE_UPLOAD,
                    CELL_BYTES,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let up_points = make_buf(
                    D3D12_HEAP_TYPE_UPLOAD,
                    POINT_BYTES,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let readback = make_buf(
                    D3D12_HEAP_TYPE_READBACK,
                    256,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );

                let mut ptr = std::ptr::null_mut();
                up_light.Map(0, None, Some(&mut ptr)).unwrap();
                for (i, &(_, rgb, _, _)) in inputs.iter().enumerate() {
                    ptr.cast::<u32>().add(i).write(pack_rgb9e5(rgb));
                }
                up_light.Unmap(0, None);

                up_depth.Map(0, None, Some(&mut ptr)).unwrap();
                for i in 0..12usize {
                    ptr.cast::<f32>().add(i).write(0.1);
                }
                up_depth.Unmap(0, None);

                up_cells.Map(0, None, Some(&mut ptr)).unwrap();
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, CELL_BYTES as usize);
                let mean_at = ptr.cast::<f32>().add((CELLS as usize) * 4);
                std::ptr::copy_nonoverlapping([0.2f32, 0.2, 0.2, 1.0].as_ptr(), mean_at, 4);
                up_cells.Unmap(0, None);

                up_points.Map(0, None, Some(&mut ptr)).unwrap();
                let floats = ptr.cast::<f32>();
                let count = (POINT_BYTES / 16) as usize;
                for i in 0..count {
                    std::ptr::copy_nonoverlapping(
                        [0.0f32, 0.0, 0.0, 0.2].as_ptr(),
                        floats.add(i * 4),
                        4,
                    );
                }
                up_points.Unmap(0, None);

                let heap: ID3D12DescriptorHeap = harness
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 2,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        ..Default::default()
                    })
                    .unwrap();
                let step = harness
                    .device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                    as usize;
                let cpu0 = heap.GetCPUDescriptorHandleForHeapStart();
                let cpu1 = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu0.ptr + step,
                };
                harness.device.CreateShaderResourceView(&depth, None, cpu0);
                harness.device.CreateUnorderedAccessView(
                    &light,
                    None::<&ID3D12Resource>,
                    None,
                    cpu1,
                );
                let gpu0 = heap.GetGPUDescriptorHandleForHeapStart();
                let gpu1 = D3D12_GPU_DESCRIPTOR_HANDLE {
                    ptr: gpu0.ptr + step as u64,
                };

                let placed = |resource: &ID3D12Resource, format| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(resource),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: format,
                                Width: 12,
                                Height: 1,
                                Depth: 1,
                                RowPitch: 256,
                            },
                        },
                    },
                };
                let sub = |resource: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(resource),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };

                // Upload depth, cells, and points once.
                harness.list.CopyTextureRegion(
                    &sub(&depth),
                    0,
                    0,
                    0,
                    &placed(&up_depth, DXGI_FORMAT_R32_FLOAT),
                    None,
                );
                harness.list.CopyBufferRegion(&pass.cells, 0, &up_cells, 0, CELL_BYTES);
                harness.list.CopyBufferRegion(&pass.points, 0, &up_points, 0, POINT_BYTES);
                crate::barstat::rb(&harness.list, &[
                    transition(
                        &depth,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    ),
                    transition(
                        &pass.cells,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    ),
                    transition(
                        &pass.points,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    ),
                ]);
                harness.submit_and_wait();

                for scrub_on in [false, true] {
                    let list = &harness.list;
                    list.CopyTextureRegion(
                        &sub(&light),
                        0,
                        0,
                        0,
                        &placed(&up_light, DXGI_FORMAT_R32_UINT),
                        None,
                    );
                    crate::barstat::rb(list, &[transition(
                        &light,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    )]);

                    // RS: RootConstants(14, b0), SRV(t0)=depth, UAV(u0)=light, UAV(u1)=cells, UAV(u2)=points.
                    let mut words = [0u32; WORDS];
                    words[0] = 1.0f32.to_bits(); // level
                    words[1] = 0.0f32.to_bits(); // constant
                    words[2] = 0.0f32.to_bits(); // strength
                    words[3] = 0.6f32.to_bits(); // radius
                    words[4] = 0.1f32.to_bits(); // near
                    words[5] = 0.45f32.to_bits(); // tan_y
                    words[6] = 12; // width
                    words[7] = 1; // height
                    words[8] = 0.04f32.to_bits(); // follow
                    words[9] = 4.0f32.to_bits(); // most
                    words[10] = 0.0f32.to_bits(); // air
                    words[11] = 0.0f32.to_bits(); // once
                    words[12] = u32::from(scrub_on); // chroma_scrub
                    words[LEAST] = 1.0f32.to_bits(); // least (without rays)

                    list.SetDescriptorHeaps(&[Some(heap.clone())]);
                    list.SetComputeRootSignature(&pass.root);
                    list.SetPipelineState(&pass.raise);
                    list.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
                    list.SetComputeRootDescriptorTable(1, gpu0);
                    list.SetComputeRootDescriptorTable(2, gpu1);
                    list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                    list.Dispatch(2, 1, 1);

                    crate::barstat::rb(list, &[transition(
                        &light,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    list.CopyTextureRegion(
                        &placed(&readback, DXGI_FORMAT_R32_UINT),
                        0,
                        0,
                        0,
                        &sub(&light),
                        None,
                    );
                    crate::barstat::rb(list, &[transition(
                        &light,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                    harness.submit_and_wait();

                    readback.Map(0, None, Some(&mut ptr)).unwrap();
                    let got = std::slice::from_raw_parts(ptr.cast::<u32>(), 12);
                    for (i, &(name, input_rgb, scrub_off, scrub_when_on)) in
                        inputs.iter().enumerate()
                    {
                        let out_rgb = unpack_rgb9e5(got[i]);
                        let should_scrub = if scrub_on { scrub_when_on } else { scrub_off };
                        let want = if should_scrub {
                            [0.2, 0.2, 0.2]
                        } else {
                            input_rgb.map(|c| c.max(0.2))
                        };
                        for ch in 0..3 {
                            assert!(
                                (out_rgb[ch] - want[ch]).abs() < 0.015,
                                "{label} scrub={scrub_on} pixel {i} ({name}) ch {ch}: got {out_rgb:?}, want {want:?}"
                            );
                        }
                    }
                    readback.Unmap(0, None);
                }

                if let Ok(queue) = harness.device.cast::<ID3D12InfoQueue>() {
                    let mut severities = [
                        D3D12_MESSAGE_SEVERITY_CORRUPTION,
                        D3D12_MESSAGE_SEVERITY_ERROR,
                    ];
                    let filter = D3D12_INFO_QUEUE_FILTER {
                        AllowList: D3D12_INFO_QUEUE_FILTER_DESC {
                            NumSeverities: severities.len() as u32,
                            pSeverityList: severities.as_mut_ptr(),
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    queue.PushRetrievalFilter(&filter).unwrap();
                    assert_eq!(
                        queue.GetNumStoredMessagesAllowedByRetrievalFilter(),
                        0,
                        "{label}: D3D12 debug layer errors"
                    );
                    queue.PopRetrievalFilter();
                } else {
                    assert!(
                        !debug,
                        "{label}: expected D3D12 info queue under VICTORY_D3D12_DEBUG=1"
                    );
                }
            }
            ran += 1;
        }
        assert!(ran > 0, "no D3D12 device available for ambient chroma test");
    }
}
