# Font Fallback and Ligature Resolution — Design

> **Status: proposal, not implemented.** No code has been written against this
> document yet. It records four decisions taken by the maintainer (D1–D4
> below) and works them into a concrete design against the current tree
> (`release`, Alacritty 0.17 + Kitty graphics fork).
>
> Scope is deliberately split: layers A–D (§4) are the feature; the
> Ghostty-style per-codepoint constraint tables are explicitly out of scope
> (§1.2). Effort is estimated in §12.

## 0. Summary

Alacritty already ships a complete Nerd Font inside the binary
(`SymbolsNerdFont` is *not* used — the bundled face is **JetBrainsMono Nerd
Font Mono**, four styles, ~10.3 MB). It is registered in-memory and used as the
**default primary family**, but it is invisible to every other family: a user
who sets `font.normal.family = "Fira Code"` gets Nerd Font glyphs only if the
system fontconfig stack happens to provide them.

This design makes the bundled face a **first-class fallback participant**
rather than only a primary family, and re-ranks the code-drawn glyph layer
underneath it. The result is a five-rank resolution ladder:

| Rank | Participant | Supplies |
|---|---|---|
| 1 | Configured font (per style) | glyphs and ligatures it has |
| 2 | Sprite glyphs (code-drawn, `builtin_font.rs`) | box drawing / powerline the configured font lacks; cell-exact by construction |
| 3 | Bundled in-memory font (per style) | Nerd Font glyphs; any other glyph missing from ranks 1–2 |
| 4 | System fontconfig / CoreText / DirectWrite chain | everything else |
| 5 | `.notdef` | placeholder |

When no family is configured, rank 1 *is* the bundled font, so it wins
outright; the only visible change for the default configuration is that a
configured font now beats the code-drawn layer for the characters it actually
has (D3).

## 1. Goals and non-goals

### 1.1 Goals

- G1: A configured family that provides a Nerd Font glyph keeps its own glyph.
- G2: If it does not, the bundled font provides it — without installing
  anything, without disk extraction, without OS font registration.
- G3: If a ligature sequence is *not* ligated by the configured font but *is*
  ligated by the bundled font, the sequence is shaped by the bundled font.
- G4: Cell geometry is never changed by fallback: one grapheme occupies the
  same columns regardless of which participant drew it.
- G5: The feature is inert on platforms without in-memory font support; it must
  not regress them.

### 1.2 Non-goals

- Per-codepoint constraint tables (Ghostty's `nerd_font_attributes.zig` +
  generated LUT). Symbols from the bundled face are aligned to the JetBrains
  Mono grid, so they will be slightly small next to a very different primary.
  Fixing that properly is a separate project (§13, Q1).
- Shipping a second font asset (`SymbolsNerdFont`) — the bundled JetBrains
  face already covers the full Nerd Font set at zero marginal size.
- Generic `font.fallback = ["family", …]` configuration (the upstream-shaped
  feature, Alacritty RFC #957). This design is narrower and can later be
  expressed in terms of it.
- Making the feature available on macOS/Windows. Both rasterizers lack
  in-memory registration today; the trait defaults make the feature a no-op
  there rather than a build break (§9.6).

## 2. Current state (evidence)

### 2.1 The four participants

| Participant | Implementation | Coverage | Registered |
|---|---|---|---|
| Configured font | `crossfont` FreeType/CoreText/DirectWrite | whatever the family has | `GlyphCache::compute_font_keys` |
| Embedded font | `alacritty/src/embedded_font.rs` + `build.rs` | full NF set + Latin/Greek/Cyrillic | `embedded_font::register` at `display/mod.rs:424` |
| Code-drawn | `alacritty/src/renderer/text/builtin_font.rs` | U+2500–259F, U+1FB00–1FB3B, U+1FB82–1FB8B, U+E0B0–E0B7 | compile-time |
| System chain | `crossfont` `FallbackList` from `FcFontSort` | ambient | lazily per primary `FontKey` |

#### 2.1.1 Naming: "builtin" means two different things

Both are inside the binary, which is why the names collide. They are different
mechanisms:

| | Sprite (code-drawn) | Bundled (in-memory font) |
|---|---|---|
| Artifact | 1,046 lines of Rust (`builtin_font.rs`, ~40 KB) | 4 × TTF, 9.9 MB |
| Mechanism | `builtin_glyph()` draws a bitmap from `Metrics` | `FT_New_Memory_Face` over `include_bytes!` |
| Has a cmap? | No — a fixed range check (`is_builtin`) | Yes |
| Coverage | ~238 codepoints: U+2500–259F, U+1FB00–1FB3B, U+1FB82–1FB8B, U+E0B0–E0B7 | thousands: full Nerd Font set + Latin/Greek/Cyrillic |
| GSUB / ligatures | No | Yes |
| Shaped? | No — per character only | Yes |
| Sizing | computed to fit the cell exactly | FreeType at ppem; em-relative, may overflow |
| Styles | one drawing | 4 faces (regular, bold, italic, bold-italic) |
| Can be the primary family? | No | Yes — it *is* the default when none is configured |
| Why it exists | font box glyphs show seams at cell boundaries | guarantee Nerd Font glyphs with nothing installed |

From here on the doc says **sprite** for the code-drawn layer and **bundled** for
the in-memory font. Existing identifiers keep their names (`builtin_font.rs`,
`builtin_box_drawing`) so the design does not force a rename of shipped config.

### 2.2 Where resolution happens today

- **Unshaped path**: `GlyphCache::get` (`glyph_cache.rs:253`) consults
  `builtin_font::builtin_glyph` **first** and only then calls
  `rasterizer.get_glyph`, which resolves the character through
  `face_for_glyph` → `load_face_with_glyph` (`ft/mod.rs:611`, `:621`) across the
  fontconfig fallback list. In-memory fonts are never part of that list: they
  are found only by exact `(family, slant, weight)` match in
  `load_font` → `memory_font_key` (`ft/mod.rs:344`–`:360`).
- **Shaped path**: `draw_run` (`renderer/text/mod.rs:158`) picks **one**
  `FontKey` per run via `determine_font_key`, calls `shape_run`
  (`glyph_cache.rs:384`), which shapes the whole run against that one face and
  returns `ShapedGlyphSpec::GlyphIndex(u32)`. `get_shaped` (`:410`) rasterizes
  that index against the same face. Glyph id `0` is the only fallback trigger:
  it is downgraded to `ShapedGlyphSpec::Char(c)` (`:494`–`:500`), which re-enters
  `get()` and therefore the normal fallback path.
- **Code-drawn interaction while shaping**: `builtin_cluster_char` (`:535`)
  overrides single-character clusters whose glyph the *font already has*, so
  that box drawing tiles without seams.

### 2.3 What already works, and must keep working

- Ligatures already shape from the bundled font when it is the primary face:
  `load_shaped_font` (`:546`) prefers `rasterizer.memory_font_data(key)` over the
  filesystem, so no face is ever written to disk.
- Per-character fallback already survives shaping: a `.notdef` cluster becomes
  `Char(c)` and re-enters `get()`. Since Nerd Font icons are always
  single-character clusters, cluster→cell mapping is preserved. This is why
  resolution alone fixes the icon case without touching the shaper.
- Runs are already homogeneous in line, colors and flags (`text_run.rs:120`),
  and the cursor/selection break them. Anything this design does per run
  inherits that correctness for free.

## 3. Decisions

| Id | Decision | Consequence |
|---|---|---|
| **D1** | If the configured font covers a ligature sequence but does not ligate it, the sequence switches to the bundled font. | Whole sequence renders in the bundled face; visible font change, but a ligature appears. |
| **D2** | Only the missing characters switch to the bundled font. | Per-cluster fallback; ligatures that the configured font *does* provide keep forming around icons. |
| **D3** | The configured font wins over code-drawn glyphs; code-drawn is used only when the configured font lacks the glyph. | `builtin_font.rs` is demoted below the configured face, but stays above the embedded fallback so box drawing stays seam-free (§10.1). |
| **D4** | If no family is configured, the bundled font is primary. | Already true on Linux (`embedded_font::default_family`); no change needed. |

### 3.1 The ladder, precisely

```
resolve(character c, style s) -> Participant
  1. configured_font(s)            if it has a cmap entry for c
  2. code_drawn                    if builtin_font::is_builtin(c) and the layer is enabled
  3. embedded_font(s)              if its fallback ranges contain c and it has a cmap entry
  4. system_chain(configured_font)
  5. .notdef
```

Ranks 2 and 3 are both "the built-in font" from the user's point of view. The
code-drawn layer ranks first among them because its glyphs are drawn to the
cell, so they tile without seams; the bundled face is the general-purpose
supplier of Nerd Font glyphs. Swapping the two is a one-line change to the
registration order (§10.1), not a code change.

Two details that are easy to get wrong:

- Step 2 is **range-limited**. The bundled registration declares fallback
  ranges (Nerd Font icon planes, §5.1); a character outside them never resolves
  there, even if the face happens to contain it. Without this, JetBrains Mono
  would silently supply Latin/Greek/Cyrillic before the system chain and mix
  fonts for ordinary text.
- Step 1/2 are **per style**. `bold` text resolves against the bold
  registrations, with a documented fallback to the normal style when a style
  registration is absent.

## 4. Architecture

One resolution authority; three consumers.

```
                    FontStack (crossfont)
     ┌──────────────────────────────────────────────┐
     │  faces: [configured, sprite, bundled, system]  ← order is the ladder
     │  resolve(c, style) -> FaceId                 │
     │  itemize(text, style) -> [(range, FaceId)]   │  = resolve in bulk
     └───────────────┬──────────────────────────────┘
                     │
         ┌───────────┴────────────┐
         ▼                        ▼
  ligature policy           shaping (harfrust)
  (may move a range)        (FaceId, data) -> [(gid, cluster)]
         │                        │
         └───────────┬────────────┘
                     ▼
              rasterize(face, size, Target)
              no fallback: the face is explicit
```

Nothing below `FontStack` makes a font decision; nothing above it owns a font
rule. §4.1 explains why the earlier layer-per-feature model could not achieve
that.

### 4.1 Why the layer model was wrong

The design above distributes responsibility by *feature*: A resolves glyphs, B
itemizes runs, C reassigns ligatures, D ranks sprite glyphs. Each is coherent
on its own, but together they create **three answers to the same question** —
"which face owns this character?"

- crossfont answers it per character inside `get_glyph` →
  `face_for_glyph` → `load_face_with_glyph` (`ft/mod.rs:247`, `:611`, `:621`);
- the itemizer answers it per run, in the app;
- `GlyphCache::get` answers it a third time with a rank branch for the sprite
  layer.

Three answers means three chances to disagree, three places to change an
ordering, and three test surfaces. Every small trade-off in §4.6.1 —
`Face` duplicated across crates, per-size attachment, probe churn,
branch-versus-policy — is a symptom of that, not an independent problem.

The fix is not to move the layers around. It is to collapse the question into a
single component and make everything else a consumer.

### 4.2 One authority: `FontStack`

New module `crossfont::stack`:

```rust
pub struct FaceId(u64);                      // opaque, size-INDEPENDENT

pub enum FaceSource {
    System(PatternHash),                     // fontconfig / CoreText / DirectWrite
    Memory(usize),                           // in-memory registration
    Sprite(Rc<dyn SpriteFace>),            // code-drawn, app-supplied pixels
}

pub struct FaceSpec {
    pub source: FaceSource,
    pub style: (Slant, Weight),
    pub ranges: Option<Vec<RangeInclusive<char>>>,  // eligibility as a fallback
    pub size_adjust: SizeAdjustment,
}

pub enum Target { Char(char), GlyphIndex(u32) }

pub struct FontStack { /* per-style ordered faces + registrations */ }

impl FontStack {
    pub fn register(&mut self, spec: FaceSpec) -> Result<FaceId, Error>;
    pub fn resolve(&self, c: char, style: Style) -> Option<FaceId>;
    pub fn itemize(&self, text: &str, style: Style) -> Vec<(Range<usize>, FaceId)>;
    pub fn covers(&self, face: FaceId, c: char) -> bool;
    pub fn data(&self, face: FaceId) -> Option<FaceData<'_>>;
    pub fn metrics(&mut self, style: Style, size: Size) -> Result<Metrics, Error>;
    pub fn rasterize(
        &mut self,
        face: FaceId,
        size: Size,
        target: Target,
    ) -> Result<RasterizedGlyph, Error>;
}
```

Five properties carry the whole design:

1. **`FaceId` is size-independent.** Today a fontconfig face's `FontKey` embeds
   `pixelsize` (`pattern.add_pixelsize(size)` at `ft/mod.rs:520`, hashed at
   `:536`), while a memory font's key does not. The same face therefore has one
   identity per size on one path and a stable identity on the other. That
   asymmetry is what forced per-size fallback attachment and probe churn;
   `FaceId` removes it. `Size` is a *render parameter*, exactly as it already is
   for `set_char_size`, and per-size state (bitmap `pixelsizefixupfactor`) moves
   into a `(FaceId, Size)` side table inside the backend.
2. **Order is data.** The stack holds an ordered face list per style. `Sprite`
   and `Memory` are entries like any other, so the ladder is a registration
   order, not an `if` in `get`.
3. **`resolve` is the only fallback authority.** `rasterize` is face-explicit
   and never falls back: `Target::Char(c)` on a face that lacks `c` yields
   `MissingGlyph`, full stop. This removes today's hidden asymmetry where
   `get_glyph` falls back but `get_glyph_by_index` does not (`ft/mod.rs:247`
   vs `:262`) — the distinction becomes a type-level one, with no hidden
   behaviour on either side.
4. **`data()` is the shaping bridge.** It replaces `memory_font_data` plus
   `font_path` with one return type, so the shaper never needs to know which
   kind of face it is looking at:
   ```rust
   pub enum FaceData<'a> { Bytes(&'a [u8]), Path(&'a Path, u32) }
   ```
5. **No per-window state.** The stack holds registrations and faces, not
   geometry or caches, so it is safe to share. The *bytes* are `&'static [u8]`
   from `include_bytes!`; registering them through `new_memory_face2` avoids the
   per-`Display` heap copy that §9.7 describes. Sharing the stack itself across
   windows is then a plain `Rc<RefCell<_>>` refactor, not a redesign.

### 4.3 Resolution and itemization are one function

`itemize` is `resolve` applied to a text and coalesced:

```rust
pub fn itemize(&self, text: &str, style: Style) -> Vec<(Range<usize>, FaceId)> {
    text.char_indices()
        .filter_map(|(i, c)| self.resolve(c, style).map(|f| (i..i + c.len_utf8(), f)))
        .coalesce_by_face()
}
```

Keeping them in one type is the point: there is no app-side copy of the ordering
to drift from crossfont's. It also settles the earlier "is itemization layout or
font resolution?" question — it is bulk resolution, so it belongs with resolution,
and the app keeps only *shaping* (which needs a shaper, features and a cache).

The cost is allocation per run. Mitigation: the app caches itemization by
`(FaceId, text)` exactly as it caches shaped runs today, and `itemize` gains a
`&mut Vec` variant for the hot path.

### 4.4 Sprite glyphs are a face, not a branch

`FaceSource::Sprite` makes the code-drawn layer an ordinary stack entry whose
position decides when it wins. The pixels stay in the app, behind a small trait,
so crossfont does not acquire drawing code or config types:

```rust
pub trait SpriteFace {
    fn covers(&self, c: char) -> bool;
    fn glyph(
        &self,
        c: char,
        metrics: &Metrics,
        offset: (i8, i8),
        glyph_offset: (i8, i8),
    ) -> Option<RasterizedGlyph>;
}
```

`FontStack::register` takes `FaceSource::Sprite(Rc<dyn SpriteFace>)`.
`rasterize(FaceId::sprite(), ..)` delegates to the trait. Consequences:

- `builtin_cluster_char` (`glyph_cache.rs:535`) is deleted, and so is the rank
  branch in `get`;
- D3 becomes a registration order (`configured, sprite, bundled, system`)
  instead of code;
- the sprite layer is testable through the stack with a fake trait impl.

**The sprite is a *derived* face, not an independent font.** It has no cmap, no
GSUB, no advances, no metrics and no em. Its geometry is a function of the grid:
`builtin_glyph(c, metrics, offset, glyph_offset)` derives every coordinate from
the primary face's `average_advance`, `line_height` and `descent`. That is
exactly why it tiles seamlessly — it is defined in **cell space**, while fonts
are defined in **em space** — and it also means its output changes when the
configured family changes.

Two consequences for the stack:

- `FaceSource::Sprite` instances carry a metrics snapshot, and the stack
  re-registers them (issuing a new `FaceId`) whenever grid metrics change,
  mirroring Ghostty's `reloadMetrics()` (`src/font/SharedGrid.zig:137`). That
  makes `(FaceId, Size, Target)` a sound cache key without relying on the app to
  remember `reset_glyph_cache`. Today that coupling is implicit: any `Font`
  change sets `clear_font_cache` (`display/mod.rs:686`) and the reset happens at
  `:783`.
- `rasterize` injects the stack's current metrics; the sprite face never
  receives them from a caller, so there is exactly one source.

### 4.5 Font size and cross-font scaling

Two independent questions: does fallback survive font size and DPI changes, and
do glyphs from different faces look right next to each other?

#### 4.5.1 Size propagation — works, with one attachment rule

Faces are **size-independent**. `render_glyph` applies the pixel size per glyph
via `set_char_size(pixelsize)` (`ft/mod.rs:433`), for whichever face answered.
A memory face is therefore built once and serves every size, which is what
makes §4.2's eager face construction safe.

`Size` is not integer pixels: it stores micro-points (`Size(u32)` scaled by
1,000,000, `lib.rs:112`–`145`), `as_px()` converts at 96 DPI, and DPI handling
is `config.font.size().scale(scale_factor)` (`display/mod.rs:426`). Fractional
scales (1.25, 1.5) therefore survive to rasterization, where FreeType rounds to
1/64 px. Fallback glyphs are rendered with the *same* `Size` as the primary,
because `GlyphKey.size` is propagated unchanged into `render_glyph`.

One hazard used to fall out of this, and its removal is a good test of the
refactor: the fontconfig primary `FontKey` embeds the pixel size
(`pattern.add_pixelsize(size)` at `ft/mod.rs:520`, hashed at `:536`), so every
zoom, DPI change or `update_font_size` call produced new primary keys, and any
fallback state keyed by them had to be re-attached per size. With `FaceId`
(§4.2) identity no longer depends on size, so the attachment problem disappears
by construction; T11 stays in the test plan as a regression guard for the
`FaceId` scheme.

The ligature probe (§6.4) is likewise size-independent (GSUB does not depend on
ppem) and is now keyed by `FaceId`, so a zoom no longer invalidates it.

#### 4.5.2 Geometry — correct

All faces are rasterized at the same pixel em size and share the primary's
geometry:

- **Baseline**: `load_glyph` subtracts the primary's `metrics.descent`
  (`glyph_cache.rs:309`), so fallback glyphs sit on the primary's baseline.
- **Cell**: `compute_cell_size` derives width/height from the primary's
  `average_advance` and `line_height` (`display/mod.rs:1778`), floored to whole
  pixels. Fallback never changes the grid.
- **Zero-width adjustment** uses the primary's `average_advance`
  (`glyph_cache.rs:317`).

#### 4.5.3 Optics — same point size, not same apparent size

The em size is equalized; the *design* is not. Measured from the assets in this
tree:

| | units/em | ascent | descent | line | x-height | adv `0` |
|---|---|---|---|---|---|---|
| JetBrainsMono Nerd Font Mono | 1000 | 1.020 | −0.300 | 1.320 | 0.550 | 0.600 |
| DejaVu Sans Mono | 2048 | 0.928 | −0.236 | 1.164 | — | 0.602 |

(values in em; measured with a `head`/`hhea`/`OS/2`/`hmtx` parse of the embedded
`JetBrainsMonoNerdFontMono-Regular.ttf` and the system `DejaVuSansMono.ttf`)

At a 14 px em that is an 18.5 px line box versus 16.3 px — a 13% difference in
apparent size for glyphs that are nominally the same size. Three consequences:

1. **Apparent size.** Symbols drawn to JetBrains' em will look slightly large
   next to a smaller-x-height primary and small next to a larger one. This is
   the standard behavior of every terminal that does fallback, not a defect of
   this design.
2. **Advance overflow.** The cell is the primary's floored advance; JetBrains'
   is 0.600 em. With a narrower primary (Iosevka-class, 0.5 em) an icon designed
   for 0.6 em is wider than its cell. The renderer ignores
   `RasterizedGlyph.advance` and clips nothing, so it **overlaps** the next cell
   instead of shrinking.
3. **Vertical overflow.** Icons taller than the primary's line box bleed into
   the row above/below, again unclipped.

Hinting does not help: both faces go through FreeType with `TARGET_LIGHT` and
`RenderMode::Normal`, but grid-fitting is per-face, so stroke alignment at
small sizes will not match the primary exactly.

#### 4.5.4 Mitigation — per-face `SizeAdjustment`

Ghostty solves the apparent-size problem with `SizeAdjustment::{
None, IcWidth, ExHeight, CapHeight, LineHeight }` and the overflow cases with
per-codepoint constraints. The first is cheap enough to include here:

```rust
// crossfont, on FaceSpec
pub enum SizeAdjustment { None, IcWidth, ExHeight }
```

When a fallback face is registered, compute one scale factor from the pair —
`primary_x_height / fallback_x_height` for `ExHeight`, `primary_advance /
fallback_advance` for `IcWidth` — and apply it in `rasterize` as
`pixelsize * factor` for that face only. `freetype-rs` exposes
`TrueTypeOS2Table::x_height()` (`tt_os2.rs:124`), and the advance is already
available from `full_metrics`, so both factors are computable at registration
with no new parsing, and they recompute only when metrics change (font size or
DPI), never per glyph.

This normalizes apparent size once per face and is a one-multiply change. The
per-codepoint constraint table remains out of scope (§1.2) and is only needed
for the overflow cases and for symbols that are not vertically centred.

### 4.6 Layering — what belongs in the font crate

libghostty owns the whole font stack: `src/apprt/embedded.zig` (the C surface the
macOS/iOS frontends link against) imports `../font/main.zig` and
`../renderer.zig`, and only the terminal-only build (`-Demit-lib-vt`) drops them.
Frontends pass configuration and consume surfaces; they never own font policy.
That is what makes Ghostty's design possible: the sprite face, the bundled Nerd
Font, shaper selection and per-codepoint resolution are all core code.

Alacritty's crate split is different — `alacritty_terminal` owns the grid and
has no font types at all, while `alacritty` owns fonts, shaping and GL. Mapping
this design onto that split:

| Concern | Home | libghostty equivalent | Verdict |
|---|---|---|---|
| Resolution + fallback | `crossfont::FontStack::resolve` | `src/font/CodepointResolver.zig` | matches: crate-level |
| Itemization | `crossfont::FontStack::itemize` | `src/font/shaper/run.zig` (the face split) | matches: crate-level (bulk resolve) |
| Ligature policy | `alacritty/renderer/text/shaping.rs` | `src/font/shaper/*` | app-level: needs the shaper |
| Code-drawn glyphs | order in `crossfont`, pixels in `alacritty` | `src/font/sprite/Face.zig` | split by nature: policy vs pixels |

#### 4.6.1 Recommendation

Carry each concern to the layer that already owns its inputs, and add **no new
crate**. One dependency direction (`alacritty → crossfont`), unchanged:

```
alacritty_terminal        (untouched: grid, widths, no font types)
        │  RenderableCell / TextRun
        ▼
alacritty::renderer::text
  ├── shaping.rs       harfrust: (text, FaceId) -> [(gid, cluster)] + probes
  ├── glyph_cache.rs   caching (FaceId, Size, Target) + atlas upload
  └── builtin_font.rs  impl crossfont::SpriteFace — pixels only
        │
        ▼
crossfont
  ├── stack.rs         FontStack: resolve, itemize, covers, data, metrics, rasterize
  └── ft/ darwin/ directwrite: FaceId, size-independent faces, Target
```

Why this split, rather than a crate (libghostty's shape) or leaving everything
in one file (today's shape):

- **crossfont owns resolution and itemization because they are one function.**
  `itemize` is `resolve` applied in bulk and coalesced (§4.3). Once that is
  visible, the earlier objection — "itemization is layout, so it is app-level" —
  dissolves: it is font-domain bulk resolution, and keeping it next to `resolve`
  is precisely what prevents the two from drifting apart.
- **Shaping stays in the app.** It needs `harfrust`, a feature set and a shaped
  cache; putting it in crossfont would pull a shaping dependency into a crate
  whose contract is platform font loading. It consumes `data()` and `FaceId`,
  so it never re-decides faces.
- **The sprite layer splits by nature, not by convenience.** Ordering is font
  policy (crossfont); pixel generation is rendering (the app). The `SpriteFace`
  trait is the seam, and it is deliberately tiny — `covers` and `glyph` — so it
  carries no config types and no `TextRun`.
- **No new crate.** Alacritty's crates exist for reasons: `alacritty_terminal`
  for reuse by other frontends, `crossfont` for platform abstraction,
  `alacritty_config` for the derive machinery. A font-policy crate would exist
  for purity alone, with one consumer, in a tree that already carries three
  fork patches. The testability win is available without it: `FontStack` can be
  built over a fake backend in unit tests, and `SpriteFace` is trivial to stub.
- **`alacritty_terminal` is not the home.** It deliberately has no font types,
  and pulling `FaceId` into the VT core would invert the existing dependency
  direction.

### 4.7 What remains policy, not architecture

After the refactor, every remaining choice is a single-winner policy with
exactly one home. None is a duplicated authority; each is a decision that has
to be made because a glyph belongs to exactly one face:

| Question | Decision | Home | Why it cannot be engineered away |
|---|---|---|---|
| Can one ligature span two faces? | No | `Target::GlyphIndex` requires a `FaceId` | A glyph id is valid only for the face that produced it; GSUB is face-local. |
| Which face supplies a sequence's ligature? | Configured, unless `ligature_fallback` and the configured face does not ligate | `FontStack` policy hook | The sequence renders in exactly one face; a winner must be chosen. |
| What does "same size" mean across faces? | Equal em by default; per-face `SizeAdjustment::{ExHeight, IcWidth}` | `FaceSpec.size_adjust` | Faces differ in x-height, cap-height and advance; one normalization must be picked. |
| What if a symbol exceeds its cell? | `constraint_width` two-cell expansion when the next cell is blank (Ghostty §10.4) | `renderer/text` | The grid is fixed; the glyph may overflow, shrink or expand — one must be chosen. |
| Who wins between the sprite layer and a font? | Registration order | `FaceSpec` list | Exactly one winner per codepoint is required; the order *is* the policy. |

The claim worth making is narrower and stronger than "no trade-offs": **no
duplicated authority, no special cases, no platform dead ends.** The five
policies above are where the design is decision-dense, and each is one line of
data or one function.

### 4.8 Platform parity

`FaceSource::Memory` turns platform support into a backend task rather than an
architectural carve-out:

- **Linux/BSD** — `FT_New_Memory_Face` (already used).
- **macOS** — `CGFontCreateWithDataProvider` + `CTFontManagerRegisterGraphicsFont`
  registers an in-memory `CGFont`; prepend the resulting `CTFont` to the cascade
  list built in `darwin/mod.rs:66`–`101`.
- **Windows** — `IDWriteFactory5::CreateFontSetBuilder` over an
  `IDWriteFontFileStream` wrapping the same bytes, or `AddFontMemResourceEx`
  before creating the collection.

Each is independent, M-sized, and invisible to `FontStack`. Until then
`register` returns `Error::PlatformError`, which the app logs — a documented
capability gap, not a design exception.

## 5. Data structures and API

### 5.1 crossfont

```rust
// stack.rs
pub struct FaceId(u64);                       // opaque, size-independent

pub enum FaceSource { System(PatternHash), Memory(usize), Sprite(Rc<dyn SpriteFace>) }

pub struct FaceSpec {
    pub source: FaceSource,
    pub style: (Slant, Weight),
    /// Eligibility as a fallback; `None` means "all codepoints".
    pub ranges: Option<Vec<RangeInclusive<char>>>,
    pub size_adjust: SizeAdjustment,
}

pub enum Target { Char(char), GlyphIndex(u32) }
pub enum FaceData<'a> { Bytes(&'a [u8]), Path(&'a Path, u32) }
pub enum SizeAdjustment { None, IcWidth, ExHeight }

pub trait SpriteFace {
    fn covers(&self, c: char) -> bool;
    fn glyph(&self, c: char, metrics: &Metrics, offset: (i8, i8), glyph_offset: (i8, i8))
        -> Option<RasterizedGlyph>;
}

impl FontStack {
    pub fn register(&mut self, spec: FaceSpec) -> Result<FaceId, Error>;
    pub fn resolve(&self, c: char, style: Style) -> Option<FaceId>;
    pub fn itemize(&self, text: &str, style: Style) -> Vec<(Range<usize>, FaceId)>;
    pub fn covers(&self, face: FaceId, c: char) -> bool;
    pub fn data(&self, face: FaceId) -> Option<FaceData<'_>>;
    pub fn metrics(&mut self, style: Style, size: Size) -> Result<Metrics, Error>;
    pub fn rasterize(&mut self, face: FaceId, size: Size, target: Target)
        -> Result<RasterizedGlyph, Error>;
}
```

Notes that matter:

- `register` is idempotent for the same `(source, style)`: registering the
  bundled regular face as both the default family and an icon fallback returns
  the same `FaceId`, so one buffer and one `FT_Face` serve both roles.
- Memory bytes are `&'static [u8]` from `include_bytes!`, handed to
  `freetype-rs`'s `new_memory_face2` (which borrows rather than owning). That
  removes the per-`Display` 10 MB copy (§9.7) without a cache or a global.
- The existing `Rasterize` trait and `GlyphKey`/`FontKey` stay as a compatibility
  shim through M1–M3 and are deleted in M5. Nothing forces a big-bang migration.
- Fallback ranges (Nerd Font icon planes; note the deliberate absence of
  U+2500–259F, which is code-drawn territory):

  ```
  U+23FB..=U+23FE   power symbols
  U+2B50, U+2B58    stars / power
  U+E000..=U+F8FF   BMP private use (includes powerline U+E0A0..E0B7)
  U+F0000..=U+FFFFD plane 15 (Material Design, Font Awesome, …)
  U+100000..=U+10FFFD plane 16
  ```

### 5.2 Alacritty

```rust
// renderer/text/shaping.rs
pub struct ShapedGlyph { pub face: FaceId, pub target: Target, pub cluster: usize }

struct LigatureProbes {
    ligated: HashMap<FaceId, Arc<HashSet<&'static str>>>,
}

// renderer/text/glyph_cache.rs
cache:        HashMap<(FaceId, Size, Target), Glyph>,
shaped_runs:  HashMap<(FaceId, String), Vec<(Target, usize)>>,
shaped_fonts: HashMap<FaceId, Option<harfrust::Font>>,
```

`Target` derives `Hash + Eq`; `GlyphIndex` is only ever constructed with the
face that shaped it, which is what makes the cache key sound without runtime
checks. For sprite faces the key is sound because their `FaceId` embeds a
metrics snapshot (§4.4); a family change therefore produces new ids rather than
stale glyphs.

## 6. Algorithms

### 6.1 Resolution (single authority)

```
fn resolve(c, style) -> Option<FaceId>:
    for face in faces[style]:                     # registration order == the ladder
        if eligible(face, c) and covers(face, c):
            return Some(face)
    return None

fn eligible(face, c) = face.ranges.map_or(true, |rs| rs.iter().any(|r| r.contains(c)))
```

The ladder is the list. Configured → sprite → bundled → system is a
registration order, and D3 is one array literal.

### 6.2 Itemization (derived, cannot drift)

```
fn itemize(text, style) -> Vec<(Range<usize>, FaceId)>:
    return text.char_indices()
        .filter_map(|(i, c)| resolve(c, style).map(|f| (i..i + c.len_utf8(), f)))
        .coalesce_by_face()
```

There is deliberately no second resolution policy here; the earlier app-side
`primary_covers` / `embedded_covers` pair and its negative caches are gone.
`coalesce_by_face` merges adjacent ranges sharing a face.

### 6.3 Shaping per segment

```
fn shape_run(stack, text, style) -> Vec<ShapedGlyph>:
    segments = stack.itemize(text, style)
    segments = ligature_reassignment(stack, segments, text, style)   # §6.4
    out = []
    for (range, face) in segments:
        for (glyph_id, cluster) in shape(&text[range], face, stack.data(face)):
            out.push(ShapedGlyph { face, target: GlyphIndex(glyph_id), cluster: cluster + range.start })
    return out
```

`shape` here is the app's harfrust wrapper (`renderer/text/shaping.rs`). It asks
the stack only for `data()`; it never asks which face a character belongs to,
because that question was answered by `itemize`. The cluster rebase is the only
change `draw_run` needs to absorb: its column arithmetic
(`text_run.rs:59`, `mod.rs:181`–`198`) keeps working unchanged.

`Target::GlyphIndex` carries the face by construction, so `rasterize` needs no
fallback and the cache key `(FaceId, Size, Target)` is sound without checks.

### 6.4 Ligature probe and reassignment

```
const LIGATURE_CORPUS: &[&str] = [
    "->", "<-", "=>", "<=", "==", "===", "!=", "=/=", ">=", "|>", "<|",
    "::", ":::", "++", "--", "**", "//", "/*", "*/", ">>", "<<", "?.", "??",
];

fn probe(stack, face) -> HashSet<&'static str>:
    cached? return
    ligated = {}
    for seq in LIGATURE_CORPUS:
        if shape(seq, face, stack.data(face)).glyph_count < seq.chars().count():
            ligated.insert(seq)
    cache[face] = ligated

fn ligature_reassignment(stack, segments, text, style) -> Vec<(Range, FaceId)>:
    if !config.ligature_fallback: return segments
    configured = stack.faces(style).first()
    configured_lig = probe(stack, configured)
    embedded_lig = probe(stack, embedded_face_for(style))
    for each greedy longest match of seq in LIGATURE_CORPUS at position p:
        if seq in embedded_lig and seq not in configured_lig
           and stack covers every char of seq in embedded_face:
            override [p, p+seq.len()) with embedded_face
    re-coalesce adjacent segments
```

This is the *only* place that overrides `resolve`'s answer, and it does so for a
stated reason (D1). It is a policy hook on top of the single authority, not a
second authority: it is expressed as a transformation of `itemize` output, it is
pure given `(segments, text, probes)`, and it is unit-testable with a fake
`FontStack`.

Because the probe is keyed by `FaceId` (size-independent), zooming no longer
invalidates it — an improvement over the per-size `FontKey` scheme in §4.5.1.

## 7. Code changes by file

Migration is staged (M1–M6, §12); the old `Rasterize` API remains usable as a
shim until M5, so no step is a big-bang rewrite.

| File | Change |
|---|---|
| `crossfont/src/stack.rs` *(new)* | `FaceId`, `FaceSpec`, `FaceSource`, `Target`, `FaceData`, `SpriteFace`, `FontStack::{register, resolve, itemize, covers, data, metrics, rasterize}` |
| `crossfont/src/ft/mod.rs:344` | `FaceId` keyed by face, not by `pixelsize`: drop `add_pixelsize` from the identity hash (`:520`, `:536`); move per-size `pixelsizefixupfactor` into a `(FaceId, Size)` side table |
| `crossfont/src/ft/mod.rs:372` | `face_from_memory` takes `&'static [u8]` via `new_memory_face2`; no `Rc<Vec<u8>>` copy per registration |
| `crossfont/src/ft/mod.rs:621` | `load_face_with_glyph` becomes `FontStack::resolve`; the memory fallback map disappears into the ordered face list |
| `crossfont/src/ft/mod.rs:247` | `rasterize(face, size, Target::Char)` never falls back; `Target::GlyphIndex` is face-explicit |
| `crossfont/src/darwin/mod.rs:66`, `src/directwrite/` | Register `FaceSource::Memory` behind the same stack API (M6); trait default returns `Error::PlatformError` until then |
| `alacritty/src/embedded_font.rs` | Register the four bundled faces as `FaceSource::Memory` with `ranges = ICON_RANGES`; record the four `FaceId`s |
| `alacritty/src/config/font.rs` | `embedded_fallback: bool` (default `true`), `ligature_fallback: bool` (default `true`) |
| `alacritty/src/renderer/text/builtin_font.rs` | `impl crossfont::SpriteFace` (pixels only); register with `FaceSource::Sprite` |
| `alacritty/src/renderer/text/shaping.rs` *(new)* | harfrust wrapper: `shape(text, face, data) -> [(glyph_id, cluster)]`; ligature probes |
| `alacritty/src/renderer/text/glyph_cache.rs` | Cache keyed `(FaceId, Size, Target)`; `get`/`get_shaped` lose all fallback logic; delete `builtin_cluster_char` (`:535`) |
| `alacritty/src/renderer/text/mod.rs:158` | `draw_run`: `stack.itemize` → `shaping::shape` per segment → rebase clusters |
| `alacritty/src/renderer/text/mod.rs:144` | `determine_font_key` becomes a `Style` lookup; the stack owns the face list |

`alacritty_terminal` is untouched: cell widths stay `unicode_width`-derived
(`term/mod.rs:1429`) and fallback never changes column count.

## 8. Configuration

| Key | Type | Default | Meaning |
|---|---|---|---|
| `font.embedded_fallback` | bool | `true` | Register the bundled face as a glyph fallback (`FaceSpec.ranges`) |
| `font.ligature_fallback` | bool | `true` | Reassign unligated sequences to the bundled face (D1) |
| `font.builtin_box_drawing` | bool | `true` | Keep the code-drawn layer registered (its **position** in the ladder changes, §10.1) |
| — | env | — | `ALACRITTY_EMBED_FONTS=0` continues to disable embedding entirely at build time |

No new key is needed for D4: the default family is already the bundled font.

## 9. Edge cases

1. **Blank nonzero glyph.** A font may map a PUA codepoint to a real, empty
   glyph. `gid != 0`, so no fallback fires and the icon is invisible. The guard
   in §7 (0×0 / zero advance within the icon ranges) is cheap and covers it.
2. **Covered-but-unwanted glyph.** If the configured font has *any* glyph for
   U+E0A0, it wins — D1 says so. The embedded glyph is only reachable by
   choosing a font that lacks the codepoint.
3. **Wide characters.** Runs are homogeneous in `Flags::WIDE_CHAR`
   (`text_run.rs:120`), and itemization never crosses a run, so segment
   boundaries cannot split a wide character.
4. **Combining marks.** They live in `zero_widths`, not in `text`, and are drawn
   with `glyph_cache.get` per character (`text/mod.rs:226`–`238`). They
   therefore go through `resolve` naturally, without itemization.
5. **Probe is bounded.** A sequence absent from the corpus keeps the configured
   font's behavior even if the bundled font ligates it. Documented limitation;
   expanding the corpus is a one-line change.
6. **macOS/Windows.** `FontStack::register` returns `Error::PlatformError` for
   `FaceSource::Memory` on backends without in-memory support;
   `embedded_font::register` logs and continues, so the feature is inert and
   nothing else changes. §4.8 lists the concrete parity work.
7. **Multi-window memory.** Each `Display` constructs its own rasterizer
   (`display/mod.rs:420`), so the four bundled buffers are currently heap-copied
   once per window (~10 MB each, `data.to_vec()` in `embedded_font.rs:50`).
   Handing `&'static [u8]` from `include_bytes!` to `new_memory_face2` removes
   the copy entirely (M2); the `FaceId`s are then the only per-window state.
8. **Cache invalidation.** Memory registrations are static for the process
   lifetime, so `GlyphCache.cache` cannot go stale from fallback changes. The
   ligature probe cache must be cleared in `update_font_size`/`reset_glyph_cache`
   alongside `shaped_runs`/`shaped_cache`.
9. **`update_font_size` leak (pre-existing).** `shape_run` populates
   `shaped_fonts` (`:464`) but `update_font_size` clears only `shaped_runs` and
   `shaped_cache`. It should clear `shaped_fonts` too; the probe cache adds a
   second reason.

## 10. Consequences and regressions

### 10.1 Box drawing seams (D3)

The code-drawn layer exists partly because font-provided box glyphs show seams
at cell boundaries. Under D3, any font that has U+2500–259F — including the
bundled JetBrains face, which is the default primary — wins, so seams can
reappear for the default configuration.

With `FaceSource::Sprite` this is no longer a trade-off to negotiate but an
ordering to choose, expressed once at registration:

```rust
// D3 as specified (font first)
let ladder = [configured, sprite, bundled, system];

// Ghostty's choice (sprite first, seam-free everywhere)
let ladder = [sprite, configured, bundled, system];
```

In practice the two candidate ladders are:

| Ladder | U+2500–259F source | Seams | Respects a user font that draws them |
|---|---|---|---|
| `configured → sprite → bundled → system` | configured font if it has them, else code-drawn | only when the user font has them | yes |
| `sprite → configured → bundled → system` | always code-drawn | never | no |

Both are one array. The recommendation is the first: it honours D3, and it
still routes every font that *lacks* box-drawing glyphs through the seam-free
layer. Users who want Ghostty's unconditional behaviour can be served by a
config option that reorders the array, which is now a data change rather than a
code path.

### 10.2 Visible font mixing (D1)

A reassigned sequence renders in the bundled face. In a line like
`a -> b`, the `->` may differ in style from its neighbours. This is inherent to
"ligatures are font-local" and is what D1 asks for.

### 10.3 Startup cost

Eight `FT_New_Memory_Face` calls per rasterizer (~ms total, no I/O), plus two
ligature probes of ~23 short strings per face. Negligible against the existing
per-frame shaping cache.

### 10.4 Prior art: Ghostty's sprite face

Ghostty does not ship a separate built-in *font* the way Alacritty does — it
ships a **sprite face** that is a first-class participant in the same
font stack. Reading it is the best available answer to "who should win".

- `src/font/sprite/Face.zig`: the face "quacks like a font face with regards to
  how it works with `font.Group`", exposed as `Collection.Index.Special.sprite`,
  so the renderer, atlas and caches need no special case.
- Enabled unconditionally: `SharedGrid.reloadMetrics()` does
  `self.resolver.sprite = .{ .metrics = self.metrics }`, and re-creates it on
  every metrics change. There is no config toggle anywhere in `Config.zig`.
- **It outranks every font.** `CodepointResolver.getIndex()` documents and
  implements: step 3 "If this is a sprite codepoint … then the sprite font
  always is the result", before step 4 "search loaded fonts in the order
  they're added". So for its ranges, the *configured* font never wins.
- Coverage is broad and drawn in code: 54 `draw*` functions over 8 modules —
  U+2500–257F (box), U+2580–259F (blocks), U+25E2–25E5 / U+25F8–25FA
  (geometric), U+2800–28FF (braille), U+E0B0–E0B8 / U+E0BB–E0BF / U+E0D2 /
  U+E0D4 / U+F5D0–F60D (powerline/branch), and Symbols for Legacy Computing
  (U+1CC1B–1CC3F, U+1CD00–1CDE5, U+1CE00–1CEAF, U+1FB3C–1FBEF).
- **Scaling is solved by construction.** Draw functions receive
  `metrics: font.Metrics` and paint into a cell-sized canvas; `linesChar`
  centres strokes inside `metrics.cell_width` / `cell_height` using
  `metrics.box_thickness`, and `box_thickness` comes from the configured font's
  underline thickness (`Metrics.zig:319`). A sprite therefore always fits its
  cell exactly at any size or DPI, and its stroke weight tracks the font.
  No em-to-cell conversion, no overflow, no seams.
- Shaping: special indices skip HarfBuzz entirely — "the codepoint ==
  glyph_index so we don't need to run any shaping" (`shaper/harfbuzz.zig:132`).
  Runs break on font-index change, so a sprite character can never be part of a
  ligature.
- The *font-supplied* symbol problem (Nerd Font PUA) is separate: the renderer
  applies `.size = .fit` when no per-codepoint constraint exists
  (`renderer/generic.zig:3504`) and `constraintWidth()` lets a symbol glyph
  expand to two cells when the following cell is blank (`renderer/cell.zig:250`).

Three things to take from this:

1. Sprite-wins is a defensible, deliberate choice (not an accident), which is
   why D3 is a real divergence and not just a rank tweak. If crisp tiling
   matters more than respecting the user's font for U+2500–259F, the ladder
   should be `configured → code-drawn → embedded → system`.
2. `box_thickness` from the font's underline thickness is better than
   Alacritty's `calculate_stroke_size(cell_width)` (`builtin_font.rs:991`,
   cell_width/8), which ignores the font's stroke weight.
3. `constraintWidth()`'s two-cell expansion is the answer to the overflow case
   in §4.5.3 — it is a rendering-side rule, not a per-codepoint table, and is
   far cheaper than Ghostty's Nerd Font constraint LUT.

## 11. Test plan

| # | Test | Level |
|---|---|---|
| T1 | Primary without U+E0A0 + memory fallback → `get_glyph` returns a glyph, not `MissingGlyph`; dimensions equal a direct raster of the bundled face | crossfont |
| T2 | Character outside the declared ranges → fallback not consulted; fontconfig used | crossfont |
| T3 | `GlyphCache::get(U+E0A0)` with a primary lacking PUA → non-empty glyph | alacritty |
| T4 | Itemize `"->\u{e0a0}"` → `[0..2] Primary`, `[2..] Embedded`; clusters land in columns 0 and 2 | alacritty |
| T5 | Ligature probe: a face without `liga` reports `->` absent; a face with it reports present | alacritty |
| T6 | D1 end-to-end: primary covers `-`/`>` but does not ligate → segment moves, one glyph spans two columns | alacritty |
| T7 | D1 negative: primary ligates `->` → stays in primary, embedded untouched | alacritty |
| T8 | D3: `builtin_box_drawing = true`; font has U+2500 → font glyph; neither configured nor bundled face has it → code-drawn even when a system font does | alacritty |
| T9 | Regression: existing ligature/box-drawing tests (`glyph_cache.rs:602`–`:733`) pass unchanged except where D3 intentionally flips the expectation | alacritty |
| T10 | Bold/italic runs resolve against the matching style registration | alacritty |
| T11 | Change the scale factor (1.0 → 1.25 → 2.0) and re-load: icons still resolve, and every face reports the same `FaceId` at all sizes (the invariant the `pixelsize`-in-`FontKey` scheme lacks) | crossfont |
| T12 | `SizeAdjustment::ExHeight` produces the expected per-face factor (JetBrains fallback under a DejaVu primary ≈ 1.0; under a larger-x-height primary > 1.0) | crossfont |

Manual verification: render a `ls` colour-output capture, `powerline-go`, and a
`lolcat`-style icon sample under (a) default config, (b) `family = "monospace"`,
(c) a font with its own ligatures, (d) `ligature_fallback = false`.

## 12. Phases and effort

| Phase | Work | Size |
|---|---|---|
| M1 | `crossfont::stack` skeleton: `FaceId`, `FaceSpec`, `FontStack` over the existing backends, `resolve`/`covers`/`data`; no callers yet | M |
| M2 | `FaceId` identity: drop `pixelsize` from the face hash, move size-dependent fixups to `(FaceId, Size)`; `rasterize(face, size, target)` | M |
| M3 | Port `alacritty` to the stack: registration, `resolve`-driven `get`, shaped specs carry `FaceId`; delete `memory_fallbacks` | M |
| M4 | `SpriteFace`: builtin becomes a stack entry; delete the rank branch and `builtin_cluster_char` | S |
| M5 | `FontStack::itemize` + `shaping.rs` split; `draw_run` per-segment; delete the old `Rasterize` shim | M |
| M6 | Ligature probe + reassignment (D1); `SizeAdjustment`; `constraint_width` expansion | M |
| M7 | Platform parity: macOS `CTFontManagerRegisterGraphicsFont`, Windows DWrite custom collection | M each |
| M8 | Tests T1–T12, docs, changelog | S |

M1–M4 deliver G1, G2, G4 and D3–D4 and are behavior-preserving except for the
intended ranking change, so they can land early and independently. M5 is the
shaping-contract change and should be bisectable on its own; M6 is pure policy
on top of it.

**Riskiest step: M2.** Dropping `pixelsize` from the face identity touches the
one place where crossfont's `FontKey` semantics are load-bearing (bitmap-font
`pixelsizefixupfactor`, fontconfig pattern matching). Mitigation: keep the old
key path behind the shim, and add a test that the same face at 12 px and 24 px
resolves to the same `FaceId` while rasterizing at different sizes — the exact
invariant the current code lacks.

## 13. Open questions

1. **Constraint tables.** With `FaceSource::Sprite` (M4) and
   `constraint_width` (M6) the *architectural* need for Ghostty's
   `nerd_font_attributes` LUT is gone; what remains is per-codepoint vertical
   centring and padding for icon fonts that are not JetBrains-patched. Port the
   generated table only if a real symbol font is added later.
2. **Corpus scope.** Is the 23-sequence list in §6.4 the right set, or should it
   be user-extensible (a config list, like `font.features`)? The probe is keyed
   by `FaceId`, so extending the corpus only invalidates probes.
3. **`SizeAdjustment` default.** `ExHeight` normalizes apparent size but changes
   symbol size relative to today's behavior. `None` preserves current rendering
   exactly. Pick the default deliberately; it is a one-line change either way.
4. **Upstream.** None of this is upstreamable in its current form: Alacritty's
   stated position is that fallback is the system's job, and all font work is
   queued behind RFC #957. The design should therefore stay behind config
   flags so the diff can be dropped or reshaped.

## 14. Alternatives considered

- **Ship a fontconfig snippet** (`10-nerd-font-symbols.conf`). No code, works
  for the unshaped path on Linux only, does not affect shaping, requires an
  install step, and cannot express D1. Rejected as a substitute; acceptable as
  a stopgap.
- **Extend `FallbackFont`/`FallbackList` with memory faces.** Rejected: the
  list is keyed by a size-bearing `FontKey`, lives behind a `&mut` borrow inside
  `load_face_with_glyph`, and gates on an `FcCharSet`. A separate ordered face
  list in `FontStack` avoids all three.
- **A new `alacritty-font` crate.** Rejected: single consumer, no reuse story,
  and it would not remove the one boundary that genuinely must exist
  (`crossfont` owns resolution). `FontStack` gets the same testability inside
  the existing crate.
- **Shaping inside crossfont.** Rejected: pulls `harfrust` into a platform
  loading crate. Shaping consumes `FaceData` and `FaceId` and stays in the app.
- **Code-drawn drawing inside crossfont.** Rejected: crossfont would acquire
  pixel-drawing code and grid-offset types. The `SpriteFace` trait keeps order
  in the stack and pixels in the app.
- **Keep the per-size `FontKey`.** Rejected: it makes identity depend on a
  render parameter, which is the root of the per-size fallback attachment and
  probe churn. `FaceId` + `Size`-in-`rasterize` is the same cost and removes the
  class of bug.
- **Whole-run font selection** (if anything is missing, switch the run).
  Rejected by D2.
- **Shape with the bundled face first and re-shape on `.notdef`.** Doubles
  shaping work per run and inverts D1's priority. Rejected.
- **General `font.fallback` list** (upstream #957 shape). Correct long term,
  larger surface, and does not by itself answer D1. Deferred; `FaceSpec` is a
  superset of what such a config would need.
