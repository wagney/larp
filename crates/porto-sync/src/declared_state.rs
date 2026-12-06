//! The state the game declared, per mip level, array layer and plane (piece P51, part of N7;
//! porto#547; spec `real-barriers-and-queues` section 4.0, "The declared state").
//!
//! The emulation can leave a texture in another state than the one the game declared, and
//! the game then sends no new record. A list of ours that reads that texture would read it
//! in the wrong state. This module keeps, for every mip level and array layer of every
//! texture it was told about:
//! - the **real** state: what the card has, as the lists that ran left it;
//! - the **declared** state: what the game's barrier records said, from **every** list
//!   (the emulation's too), applied in **submission** order.
//!
//! [`Tracker::submit`] takes one list's records at the moment the list is submitted, so
//! lists recorded in one order and submitted in another end in the order of submission.
//! [`Tracker::prelude`] is called before a list of ours runs, with the textures it uses: it
//! returns the moves from the real state to the declared one, and counts what it did not do.
//!
//! The work is per touched texture and per list, not per draw: a texture that no emulated
//! list touched since the last list of ours, and that was left as declared, is not looked
//! at ([`Counters::skipped_clean`]). A texture that no record ever named keeps its real
//! state and is counted ([`Counters::unnamed_textures`]). A level that no record named
//! keeps its real state inside a texture that is otherwise named.
//!
//! **Planes.** A depth-stencil texture with stencil has two planes, and a legacy barrier names
//! each plane's subresource apart: a [`Range`] holds levels, layers **and** planes, and the
//! subresource index is the D3D12 one, `(plane * layers + layer) * mips + mip`. A record that
//! names one subresource index (a level count of 0 in the records) is converted by the caller,
//! who has the shape; moves never join across planes.
//!
//! **`UNDEFINED`.** The caller does not pass a record whose state *after* is `UNDEFINED` as
//! declared (it changes neither state here: spec 4.0 makes no barrier for it), and passes a
//! record *from* `UNDEFINED` with its state after only. Handed in as declared, a record to
//! `UNDEFINED` would make [`Tracker::prelude`] move to it and set the real state to it while
//! no barrier exists, so the real state would be wrong from then on.
//!
//! **What a state is** is the caller's business: [`State`] is a number this module only
//! compares. Making the barriers that carry out a [`Move`] is P52's; the edges of a list
//! are P53's. Nothing here reads the game's memory.
//!
//! **Not proven here:** that the states the caller gives are the ones the card has, that
//! the game declares every transition (spec 4.0 says B), and how many records name a range
//! (not published yet). A record naming a range is applied to that range only.

use std::collections::{HashMap, HashSet};

/// The most mip levels of a texture this module accepts.
pub const MAX_MIPS: u32 = 16;
/// The most array layers of a texture this module accepts.
pub const MAX_LAYERS: u32 = 2048;
/// The most planes of a texture this module accepts (depth and stencil).
pub const MAX_PLANES: u32 = 2;

/// The caller's name for a texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TextureId(pub u64);

/// A state of a texture, as the caller numbers them. Only compared here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct State(pub u32);

/// How many levels, layers and planes a texture has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub mips: u32,
    pub layers: u32,
    pub planes: u32,
}

/// A box of subresources: `mip_count` levels from `mip_start`, in `layer_count` layers from
/// `layer_start`, in `plane_count` planes from `plane_start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub mip_start: u32,
    pub mip_count: u32,
    pub layer_start: u32,
    pub layer_count: u32,
    pub plane_start: u32,
    pub plane_count: u32,
}

impl Range {
    pub fn whole(shape: Shape) -> Self {
        Range {
            mip_start: 0,
            mip_count: shape.mips,
            layer_start: 0,
            layer_count: shape.layers,
            plane_start: 0,
            plane_count: shape.planes,
        }
    }

    /// One level of one layer, in plane 0.
    pub fn one(mip: u32, layer: u32) -> Self {
        Self::at(mip, layer, 0)
    }

    /// One level of one layer, in one plane.
    pub fn at(mip: u32, layer: u32, plane: u32) -> Self {
        Range {
            mip_start: mip,
            mip_count: 1,
            layer_start: layer,
            layer_count: 1,
            plane_start: plane,
            plane_count: 1,
        }
    }

    fn fits(&self, shape: Shape) -> bool {
        self.mip_count > 0
            && self.layer_count > 0
            && self
                .mip_start
                .checked_add(self.mip_count)
                .is_some_and(|e| e <= shape.mips)
            && self
                .layer_start
                .checked_add(self.layer_count)
                .is_some_and(|e| e <= shape.layers)
            && self.plane_count > 0
            && self
                .plane_start
                .checked_add(self.plane_count)
                .is_some_and(|e| e <= shape.planes)
    }

    fn indices(&self, shape: Shape) -> impl Iterator<Item = usize> {
        let mips = shape.mips as usize;
        let (ms, mc) = (self.mip_start as usize, self.mip_count as usize);
        let (ls, lc) = (self.layer_start as usize, self.layer_count as usize);
        let (ps, pc) = (self.plane_start as usize, self.plane_count as usize);
        let layers = shape.layers as usize;
        (ps..ps + pc).flat_map(move |p| {
            (ls..ls + lc).flat_map(move |l| (ms..ms + mc).map(move |m| (p * layers + l) * mips + m))
        })
    }
}

/// What a record of the game declares: these subresources are in this state from here on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Declared {
    pub texture: TextureId,
    pub range: Range,
    pub state: State,
}

/// What a list left on the card: these subresources really are in this state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Left {
    pub texture: TextureId,
    pub range: Range,
    pub state: State,
}

/// Whose list it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A list of the emulation: it may leave a texture in another state than declared.
    Emulated,
    /// A list of ours: what it declares, it also carried out, so those subresources are in
    /// the declared state afterwards unless [`Submission::left`] says otherwise.
    Ours,
}

/// One list's records, handed over when the list is **submitted**, in the order the list
/// recorded them.
#[derive(Clone, Debug)]
pub struct Submission {
    pub kind: Kind,
    pub declared: Vec<Declared>,
    pub left: Vec<Left>,
}

/// One move a list of ours must make before it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move {
    pub texture: TextureId,
    pub range: Range,
    pub from: State,
    pub to: State,
}

/// Why a call changed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The texture was added before.
    DuplicateTexture(TextureId),
    /// No mip levels or layers, or more than [`MAX_MIPS`] or [`MAX_LAYERS`].
    BadShape(TextureId),
    /// The caller did not add this texture.
    UnknownTexture(TextureId),
    /// An empty range, or one outside the texture.
    BadRange(TextureId),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::DuplicateTexture(t) => write!(f, "texture {} was added twice", t.0),
            Error::BadShape(t) => write!(f, "texture {} has a shape out of range", t.0),
            Error::UnknownTexture(t) => write!(f, "texture {} is not known", t.0),
            Error::BadRange(t) => write!(f, "a range of texture {} is empty or outside it", t.0),
        }
    }
}

impl std::error::Error for Error {}

/// What the tracker did and did not do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Records applied (declared and left).
    pub records: u64,
    /// Textures [`Tracker::prelude`] looked at.
    pub looked_at: u64,
    /// Textures it did not look at: used by a list of ours, but nothing touched them.
    pub skipped_clean: u64,
    /// Textures used by a list of ours that no record ever named: they keep their real
    /// state.
    pub unnamed_textures: u64,
    /// Moves handed out.
    pub moves: u64,
}

struct Entry {
    shape: Shape,
    /// Per subresource, `(plane * layers + layer) * mips + mip`.
    real: Vec<State>,
    declared: Vec<Option<State>>,
    /// A declared record has landed on this texture (the "never named" test, without a scan).
    named: bool,
}

impl Entry {
    fn index(&self, mip: u32, layer: u32, plane: u32) -> Option<usize> {
        let s = self.shape;
        (mip < s.mips && layer < s.layers && plane < s.planes).then(|| {
            (plane as usize * s.layers as usize + layer as usize) * s.mips as usize + mip as usize
        })
    }

    fn mismatch(&self) -> bool {
        self.declared
            .iter()
            .zip(&self.real)
            .any(|(d, r)| d.is_some_and(|d| d != *r))
    }
}

/// The declared and the real state of every texture it was told about.
#[derive(Default)]
pub struct Tracker {
    textures: HashMap<TextureId, Entry>,
    /// Textures that a list left in a state that may differ from the declared one.
    dirty: HashSet<TextureId>,
    counters: Counters,
}

impl Tracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// Adds a texture, every subresource really in `real`, none declared yet.
    pub fn add_texture(&mut self, id: TextureId, shape: Shape, real: State) -> Result<(), Error> {
        if shape.mips == 0
            || shape.mips > MAX_MIPS
            || shape.layers == 0
            || shape.layers > MAX_LAYERS
            || shape.planes == 0
            || shape.planes > MAX_PLANES
        {
            return Err(Error::BadShape(id));
        }
        if self.textures.contains_key(&id) {
            return Err(Error::DuplicateTexture(id));
        }
        let n = shape.mips as usize * shape.layers as usize * shape.planes as usize;
        self.textures.insert(
            id,
            Entry {
                shape,
                real: vec![real; n],
                declared: vec![None; n],
                named: false,
            },
        );
        Ok(())
    }

    /// Forgets a texture (it was destroyed). `false` when it was not known.
    pub fn remove_texture(&mut self, id: TextureId) -> bool {
        self.dirty.remove(&id);
        self.textures.remove(&id).is_some()
    }

    fn check(&self, texture: TextureId, range: &Range) -> Result<(), Error> {
        let e = self
            .textures
            .get(&texture)
            .ok_or(Error::UnknownTexture(texture))?;
        if range.fits(e.shape) {
            Ok(())
        } else {
            Err(Error::BadRange(texture))
        }
    }

    /// Applies one submitted list: its declared records in order, then what it left. A
    /// record naming an unknown texture or a bad range refuses the **whole** list: nothing
    /// is applied.
    pub fn submit(&mut self, list: &Submission) -> Result<(), Error> {
        for d in &list.declared {
            self.check(d.texture, &d.range)?;
        }
        for l in &list.left {
            self.check(l.texture, &l.range)?;
        }
        let ours = list.kind == Kind::Ours;
        let mut touched: HashSet<TextureId> = HashSet::new();
        for d in &list.declared {
            let e = self.textures.get_mut(&d.texture).expect("checked");
            for i in d.range.indices(e.shape) {
                e.declared[i] = Some(d.state);
                if ours {
                    e.real[i] = d.state;
                }
            }
            e.named = true;
            touched.insert(d.texture);
        }
        for l in &list.left {
            let e = self.textures.get_mut(&l.texture).expect("checked");
            for i in l.range.indices(e.shape) {
                e.real[i] = l.state;
            }
            touched.insert(l.texture);
        }
        self.counters.records += (list.declared.len() + list.left.len()) as u64;
        for t in touched {
            let e = &self.textures[&t];
            if list.kind == Kind::Emulated || e.mismatch() {
                self.dirty.insert(t);
            }
        }
        Ok(())
    }

    /// Before a list of ours runs: the moves from each used texture's real state to its
    /// declared one, and the real state becomes the declared one (the list runs after the
    /// moves). A texture is looked at only when a list touched it since the last time; one
    /// no record ever named gets no move and is counted. An unknown texture refuses the
    /// call whole.
    pub fn prelude(&mut self, used: &[TextureId]) -> Result<Vec<Move>, Error> {
        for t in used {
            if !self.textures.contains_key(t) {
                return Err(Error::UnknownTexture(*t));
            }
        }
        let mut seen = HashSet::new();
        let mut moves = Vec::new();
        for &t in used {
            if !seen.insert(t) {
                continue;
            }
            let e = self.textures.get_mut(&t).expect("checked");
            if !e.named {
                self.counters.unnamed_textures += 1;
                continue;
            }
            if !self.dirty.remove(&t) {
                self.counters.skipped_clean += 1;
                continue;
            }
            self.counters.looked_at += 1;
            let before = moves.len();
            moves_of(t, e, &mut moves);
            self.counters.moves += (moves.len() - before) as u64;
        }
        Ok(moves)
    }

    /// The declared state of one subresource (`None`: never named).
    pub fn declared(&self, texture: TextureId, mip: u32, layer: u32, plane: u32) -> Option<State> {
        let e = self.textures.get(&texture)?;
        e.index(mip, layer, plane).and_then(|i| e.declared[i])
    }

    /// The real state of one subresource.
    pub fn real(&self, texture: TextureId, mip: u32, layer: u32, plane: u32) -> Option<State> {
        let e = self.textures.get(&texture)?;
        e.index(mip, layer, plane).map(|i| e.real[i])
    }
}

/// The moves of one texture: runs of levels with the same change, joined across layers when
/// the next layer has the same run. Never joined across planes. Sets the real state to the
/// declared one.
fn moves_of(texture: TextureId, e: &mut Entry, out: &mut Vec<Move>) {
    let mips = e.shape.mips as usize;
    let layers = e.shape.layers as usize;
    for plane in 0..e.shape.planes as usize {
        // Indices into `out` of the moves that end at the previous layer of this plane.
        let mut open: Vec<usize> = Vec::new();
        for layer in 0..layers {
            let base = (plane * layers + layer) * mips;
            let mut now: Vec<usize> = Vec::new();
            let mut m = 0;
            while m < mips {
                let i = base + m;
                let change = e.declared[i]
                    .filter(|d| *d != e.real[i])
                    .map(|d| (e.real[i], d));
                let Some((from, to)) = change else {
                    m += 1;
                    continue;
                };
                let start = m;
                while m < mips {
                    let j = base + m;
                    match e.declared[j] {
                        Some(d) if d != e.real[j] && (e.real[j], d) == (from, to) => {
                            e.real[j] = d;
                            m += 1;
                        }
                        _ => break,
                    }
                }
                let (mip_start, mip_count) = (start as u32, (m - start) as u32);
                let joined = open.iter().copied().find(|&k| {
                    let o = &out[k];
                    o.range.mip_start == mip_start
                        && o.range.mip_count == mip_count
                        && o.from == from
                        && o.to == to
                });
                match joined {
                    Some(k) => {
                        out[k].range.layer_count += 1;
                        now.push(k);
                    }
                    None => {
                        out.push(Move {
                            texture,
                            range: Range {
                                mip_start,
                                mip_count,
                                layer_start: layer as u32,
                                layer_count: 1,
                                plane_start: plane as u32,
                                plane_count: 1,
                            },
                            from,
                            to,
                        });
                        now.push(out.len() - 1);
                    }
                }
            }
            open = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    const COMMON: State = State(0);
    const TARGET: State = State(1);
    const READ: State = State(2);
    const WRITE: State = State(3);
    const T: TextureId = TextureId(7);

    fn shape(mips: u32, layers: u32) -> Shape {
        Shape {
            mips,
            layers,
            planes: 1,
        }
    }

    fn shape_p(mips: u32, layers: u32, planes: u32) -> Shape {
        Shape {
            mips,
            layers,
            planes,
        }
    }

    fn emulated(declared: Vec<Declared>, left: Vec<Left>) -> Submission {
        Submission {
            kind: Kind::Emulated,
            declared,
            left,
        }
    }

    fn decl(t: TextureId, range: Range, state: State) -> Declared {
        Declared {
            texture: t,
            range,
            state,
        }
    }

    fn left(t: TextureId, range: Range, state: State) -> Left {
        Left {
            texture: t,
            range,
            state,
        }
    }

    #[test]
    fn an_emulated_list_leaves_a_target_the_game_declares_readable_and_gets_one_move() {
        let mut k = Tracker::new();
        k.add_texture(T, shape(1, 1), COMMON).unwrap();
        let whole = Range::whole(shape(1, 1));
        k.submit(&emulated(
            vec![decl(T, whole, READ)],
            vec![left(T, whole, TARGET)],
        ))
        .unwrap();
        let moves = k.prelude(&[T]).unwrap();
        assert_eq!(
            moves,
            vec![Move {
                texture: T,
                range: whole,
                from: TARGET,
                to: READ
            }]
        );
        // It is now in the declared state: asking again gives nothing.
        assert!(k.prelude(&[T]).unwrap().is_empty());
        assert_eq!(k.real(T, 0, 0, 0), Some(READ));
    }

    #[test]
    fn level_0_read_and_level_1_written_give_both_moves_with_no_new_record() {
        let mut k = Tracker::new();
        k.add_texture(T, shape(2, 1), COMMON).unwrap();
        // The game declared the two levels separately, in one earlier list; the emulation
        // left both as targets.
        k.submit(&emulated(
            vec![
                decl(T, Range::one(0, 0), READ),
                decl(T, Range::one(1, 0), WRITE),
            ],
            vec![left(T, Range::whole(shape(2, 1)), TARGET)],
        ))
        .unwrap();
        let moves = k.prelude(&[T]).unwrap();
        assert_eq!(
            moves,
            vec![
                Move {
                    texture: T,
                    range: Range::one(0, 0),
                    from: TARGET,
                    to: READ
                },
                Move {
                    texture: T,
                    range: Range::one(1, 0),
                    from: TARGET,
                    to: WRITE
                },
            ]
        );
    }

    #[test]
    fn levels_and_layers_with_the_same_change_join_into_one_move() {
        let mut k = Tracker::new();
        k.add_texture(T, shape(3, 4), COMMON).unwrap();
        let whole = Range::whole(shape(3, 4));
        k.submit(&emulated(
            vec![decl(T, whole, READ)],
            vec![left(T, whole, TARGET)],
        ))
        .unwrap();
        // Layer 2 level 1 is the odd one out.
        k.submit(&emulated(vec![], vec![left(T, Range::one(1, 2), WRITE)]))
            .unwrap();
        let moves = k.prelude(&[T]).unwrap();
        let from_target: u32 = moves
            .iter()
            .filter(|m| m.from == TARGET)
            .map(|m| m.range.mip_count * m.range.layer_count)
            .sum();
        let from_write: u32 = moves
            .iter()
            .filter(|m| m.from == WRITE)
            .map(|m| m.range.mip_count * m.range.layer_count)
            .sum();
        assert_eq!((from_target, from_write), (11, 1));
        // Layers 0 and 1 are one rectangle of three levels.
        assert!(moves.iter().any(|m| m.range
            == Range {
                mip_start: 0,
                mip_count: 3,
                layer_start: 0,
                layer_count: 2,
                plane_start: 0,
                plane_count: 1
            }
            && m.from == TARGET));
    }

    #[test]
    fn lists_recorded_in_one_order_and_submitted_in_another_end_in_submission_order() {
        let mut k = Tracker::new();
        k.add_texture(T, shape(1, 1), COMMON).unwrap();
        let w = Range::whole(shape(1, 1));
        let a = emulated(vec![decl(T, w, READ)], vec![]);
        let b = emulated(vec![decl(T, w, WRITE)], vec![]);
        // Recorded a then b, submitted b then a: the last submitted wins.
        k.submit(&b).unwrap();
        k.submit(&a).unwrap();
        assert_eq!(k.declared(T, 0, 0, 0), Some(READ));
        let moves = k.prelude(&[T]).unwrap();
        assert_eq!(
            moves,
            vec![Move {
                texture: T,
                range: w,
                from: COMMON,
                to: READ
            }]
        );
    }

    #[test]
    fn a_texture_no_emulated_list_touched_is_not_looked_at() {
        let mut k = Tracker::new();
        k.add_texture(T, shape(1, 1), COMMON).unwrap();
        k.add_texture(TextureId(8), shape(1, 1), COMMON).unwrap();
        let w = Range::whole(shape(1, 1));
        // Both are named by a list of ours, which carried the declared state out itself.
        k.submit(&Submission {
            kind: Kind::Ours,
            declared: vec![decl(T, w, READ), decl(TextureId(8), w, READ)],
            left: vec![],
        })
        .unwrap();
        assert!(k.prelude(&[T, TextureId(8)]).unwrap().is_empty());
        assert_eq!(k.counters().looked_at, 0);
        assert_eq!(k.counters().skipped_clean, 2);
        // An emulated list touches only one of them.
        k.submit(&emulated(vec![], vec![left(T, w, TARGET)]))
            .unwrap();
        let moves = k.prelude(&[T, TextureId(8)]).unwrap();
        assert_eq!(moves.len(), 1);
        assert_eq!((k.counters().looked_at, k.counters().skipped_clean), (1, 3));
    }

    #[test]
    fn a_texture_no_record_ever_named_keeps_its_real_state_and_is_counted() {
        let mut k = Tracker::new();
        k.add_texture(T, shape(2, 2), TARGET).unwrap();
        assert!(k.prelude(&[T]).unwrap().is_empty());
        assert!(k.prelude(&[T, T]).unwrap().is_empty());
        assert_eq!(k.real(T, 1, 1, 0), Some(TARGET));
        // Counted once per call, however many times the list names it.
        assert_eq!(k.counters().unnamed_textures, 2);
        // A level nobody named inside a named texture keeps its real state, not counted.
        k.submit(&emulated(vec![decl(T, Range::one(0, 0), READ)], vec![]))
            .unwrap();
        let moves = k.prelude(&[T]).unwrap();
        assert_eq!(
            moves,
            vec![Move {
                texture: T,
                range: Range::one(0, 0),
                from: TARGET,
                to: READ
            }]
        );
        assert_eq!(k.real(T, 1, 1, 0), Some(TARGET));
        assert_eq!(k.counters().unnamed_textures, 2);
    }

    #[test]
    fn plane_0_readable_and_plane_1_written_give_two_moves() {
        let mut k = Tracker::new();
        k.add_texture(T, shape_p(1, 1, 2), COMMON).unwrap();
        k.submit(&emulated(
            vec![
                decl(T, Range::at(0, 0, 0), READ),
                decl(T, Range::at(0, 0, 1), WRITE),
            ],
            vec![left(T, Range::whole(shape_p(1, 1, 2)), TARGET)],
        ))
        .unwrap();
        let moves = k.prelude(&[T]).unwrap();
        assert_eq!(
            moves,
            vec![
                Move {
                    texture: T,
                    range: Range::at(0, 0, 0),
                    from: TARGET,
                    to: READ
                },
                Move {
                    texture: T,
                    range: Range::at(0, 0, 1),
                    from: TARGET,
                    to: WRITE
                },
            ]
        );
        assert_eq!(k.real(T, 0, 0, 1), Some(WRITE));
        // The same change in both planes is still two moves: never joined across planes.
        let mut k = Tracker::new();
        k.add_texture(T, shape_p(2, 1, 2), COMMON).unwrap();
        let whole = Range::whole(shape_p(2, 1, 2));
        k.submit(&emulated(
            vec![decl(T, whole, READ)],
            vec![left(T, whole, TARGET)],
        ))
        .unwrap();
        let moves = k.prelude(&[T]).unwrap();
        assert_eq!(moves.len(), 2);
        assert!(
            moves
                .iter()
                .all(|m| m.range.plane_count == 1 && m.range.mip_count == 2)
        );
    }

    #[test]
    fn a_bad_call_changes_nothing() {
        let mut k = Tracker::new();
        k.add_texture(T, shape(2, 2), COMMON).unwrap();
        let w = Range::whole(shape(2, 2));
        assert_eq!(
            k.add_texture(T, shape(1, 1), COMMON),
            Err(Error::DuplicateTexture(T))
        );
        assert_eq!(
            k.add_texture(TextureId(1), shape(0, 1), COMMON),
            Err(Error::BadShape(TextureId(1)))
        );
        assert_eq!(
            k.add_texture(TextureId(1), shape(MAX_MIPS + 1, 1), COMMON),
            Err(Error::BadShape(TextureId(1)))
        );
        assert_eq!(
            k.add_texture(TextureId(1), shape(1, MAX_LAYERS + 1), COMMON),
            Err(Error::BadShape(TextureId(1)))
        );
        // A good record followed by one outside the texture: the list is refused whole.
        let bad = Range {
            mip_start: 1,
            mip_count: 2,
            layer_start: 0,
            layer_count: 1,
            plane_start: 0,
            plane_count: 1,
        };
        let list = emulated(vec![decl(T, w, READ), decl(T, bad, READ)], vec![]);
        assert_eq!(k.submit(&list), Err(Error::BadRange(T)));
        assert_eq!(k.declared(T, 0, 0, 0), None);
        let empty = Range { mip_count: 0, ..w };
        assert_eq!(
            k.submit(&emulated(vec![], vec![left(T, empty, READ)])),
            Err(Error::BadRange(T))
        );
        // Layers and planes past the end, empty counts, and a start that would overflow.
        let cases = [
            Range {
                layer_start: 1,
                layer_count: 2,
                ..w
            },
            Range {
                layer_count: 0,
                ..w
            },
            Range {
                mip_start: u32::MAX,
                mip_count: 2,
                ..w
            },
            Range {
                layer_start: u32::MAX,
                layer_count: 2,
                ..w
            },
            Range {
                plane_start: 1,
                plane_count: 1,
                ..w
            },
            Range {
                plane_count: 0,
                ..w
            },
            Range {
                plane_start: u32::MAX,
                plane_count: 2,
                ..w
            },
        ];
        for (n, r) in cases.into_iter().enumerate() {
            assert_eq!(
                k.submit(&emulated(vec![decl(T, w, READ), decl(T, r, READ)], vec![])),
                Err(Error::BadRange(T)),
                "case {n}"
            );
            assert_eq!(
                k.submit(&emulated(vec![], vec![left(T, r, READ)])),
                Err(Error::BadRange(T)),
                "left case {n}"
            );
        }
        assert_eq!(k.declared(T, 0, 0, 0), None);
        assert_eq!(
            k.add_texture(TextureId(1), shape_p(1, 1, 0), COMMON),
            Err(Error::BadShape(TextureId(1)))
        );
        assert_eq!(
            k.add_texture(TextureId(1), shape_p(1, 1, MAX_PLANES + 1), COMMON),
            Err(Error::BadShape(TextureId(1)))
        );
        let unknown = emulated(vec![decl(TextureId(99), w, READ)], vec![]);
        assert_eq!(
            k.submit(&unknown),
            Err(Error::UnknownTexture(TextureId(99)))
        );
        assert_eq!(
            k.prelude(&[T, TextureId(99)]),
            Err(Error::UnknownTexture(TextureId(99)))
        );
        assert_eq!(k.counters(), Counters::default());
        assert!(k.remove_texture(T));
        assert!(!k.remove_texture(T));
        assert_eq!(k.prelude(&[T]), Err(Error::UnknownTexture(T)));
    }

    /// A small deterministic generator: no dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, n: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
    }

    /// The simple model: one pair per subresource, and every used texture looked at.
    #[derive(Default)]
    struct Model {
        sub: BTreeMap<(u64, u32, u32, u32), (State, Option<State>)>,
    }

    #[test]
    fn it_agrees_with_a_simple_model_over_100_000_random_steps() {
        let shapes = [
            shape(1, 1),
            shape(3, 2),
            shape(2, 5),
            shape(4, 1),
            shape_p(2, 3, 2),
            shape_p(1, 1, 2),
        ];
        let states = [COMMON, TARGET, READ, WRITE, State(9)];
        let mut rng = Rng(12345);
        let mut k = Tracker::new();
        let mut m = Model::default();
        for (n, s) in shapes.iter().enumerate() {
            k.add_texture(TextureId(n as u64), *s, COMMON).unwrap();
            for mip in 0..s.mips {
                for layer in 0..s.layers {
                    for plane in 0..s.planes {
                        m.sub.insert((n as u64, mip, layer, plane), (COMMON, None));
                    }
                }
            }
        }
        // Lists recorded now, submitted later and in a different order.
        let mut pending: Vec<Submission> = Vec::new();
        let random_range = |rng: &mut Rng, s: Shape| {
            let mip_start = rng.next(s.mips as u64) as u32;
            let layer_start = rng.next(s.layers as u64) as u32;
            let plane_start = rng.next(s.planes as u64) as u32;
            Range {
                plane_start,
                plane_count: 1 + rng.next((s.planes - plane_start) as u64) as u32,
                mip_start,
                mip_count: 1 + rng.next((s.mips - mip_start) as u64) as u32,
                layer_start,
                layer_count: 1 + rng.next((s.layers - layer_start) as u64) as u32,
            }
        };
        let mut moves_seen = 0u64;
        for _ in 0..100_000 {
            match rng.next(10) {
                0..=3 => {
                    // Record a list.
                    let kind = if rng.next(4) == 0 {
                        Kind::Ours
                    } else {
                        Kind::Emulated
                    };
                    let mut list = Submission {
                        kind,
                        declared: vec![],
                        left: vec![],
                    };
                    for _ in 0..1 + rng.next(3) {
                        let t = rng.next(shapes.len() as u64);
                        let r = random_range(&mut rng, shapes[t as usize]);
                        let st = states[rng.next(states.len() as u64) as usize];
                        if rng.next(3) == 0 {
                            list.left.push(left(TextureId(t), r, st));
                        } else {
                            list.declared.push(decl(TextureId(t), r, st));
                        }
                    }
                    pending.push(list);
                }
                4..=6 if !pending.is_empty() => {
                    // Submit any recorded list, not the first.
                    let list = pending.swap_remove(rng.next(pending.len() as u64) as usize);
                    k.submit(&list).unwrap();
                    for d in &list.declared {
                        for (key, v) in m
                            .sub
                            .iter_mut()
                            .filter(|(key, _)| in_range(key, d.texture, &d.range))
                        {
                            let _ = key;
                            v.1 = Some(d.state);
                            if list.kind == Kind::Ours {
                                v.0 = d.state;
                            }
                        }
                    }
                    for l in &list.left {
                        for (_, v) in m
                            .sub
                            .iter_mut()
                            .filter(|(key, _)| in_range(key, l.texture, &l.range))
                        {
                            v.0 = l.state;
                        }
                    }
                }
                _ => {
                    // A list of ours runs, using a few textures.
                    let used: Vec<TextureId> = (0..1 + rng.next(3))
                        .map(|_| TextureId(rng.next(shapes.len() as u64)))
                        .collect();
                    let got = k.prelude(&used).unwrap();
                    let mut want: BTreeSet<(u64, u32, u32, u32, u32, u32)> = BTreeSet::new();
                    for t in used.iter().collect::<BTreeSet<_>>() {
                        for (key, v) in m.sub.iter_mut().filter(|(key, _)| key.0 == t.0) {
                            if let Some(d) = v.1.filter(|d| *d != v.0) {
                                want.insert((key.0, key.1, key.2, key.3, v.0.0, d.0));
                                v.0 = d;
                            }
                        }
                    }
                    let mut have: BTreeSet<(u64, u32, u32, u32, u32, u32)> = BTreeSet::new();
                    for mv in &got {
                        let r = mv.range;
                        for plane in r.plane_start..r.plane_start + r.plane_count {
                            for layer in r.layer_start..r.layer_start + r.layer_count {
                                for mip in r.mip_start..r.mip_start + r.mip_count {
                                    assert!(
                                        have.insert((
                                            mv.texture.0,
                                            mip,
                                            layer,
                                            plane,
                                            mv.from.0,
                                            mv.to.0
                                        )),
                                        "a subresource moved twice"
                                    );
                                }
                            }
                        }
                    }
                    assert_eq!(have, want);
                    moves_seen += want.len() as u64;
                }
            }
        }
        assert!(moves_seen > 1000, "the run exercised {moves_seen} moves");
        // The two agree on every subresource at the end.
        for ((t, mip, layer, plane), (real, declared)) in &m.sub {
            assert_eq!(k.real(TextureId(*t), *mip, *layer, *plane), Some(*real));
            assert_eq!(k.declared(TextureId(*t), *mip, *layer, *plane), *declared);
        }
    }

    fn in_range(key: &(u64, u32, u32, u32), t: TextureId, r: &Range) -> bool {
        key.0 == t.0
            && key.1 >= r.mip_start
            && key.1 < r.mip_start + r.mip_count
            && key.2 >= r.layer_start
            && key.2 < r.layer_start + r.layer_count
            && key.3 >= r.plane_start
            && key.3 < r.plane_start + r.plane_count
    }
}
