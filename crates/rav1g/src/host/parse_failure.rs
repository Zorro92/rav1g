// SPDX-License-Identifier: BSD-2-Clause
//
// This source code is subject to the terms of the BSD 2 Clause License and the Alliance for Open Media
// Patent License 1.0. If the BSD 2 Clause License was not distributed with this source code in the LICENSE
// file, you can obtain it at www.aomedia.org/license/software. If the Alliance for Open Media Patent
// License 1.0 was not distributed with this source code in the PATENTS file, you can obtain it at
// www.aomedia.org/license/patent.

//! The report of a frame whose parse fails (docs/integration.md, "When the parse of a frame fails"): one
//! log line `PARSE FAILED ...` that is not an error, and the same text as the error detail of the decode
//! call (behind "Failed to decode tile data: "). It says why (the first check of the parser that failed,
//! or what a tile of the sink ran out of and why the pool gave nothing), where (tile, superblock), which
//! frame (the decoder's count, the decode calls since the creation and since the last flush), the
//! frame's header and the reference slots as the parser and the host had them.
//!
//! The text is made only for a frame that fails. Per frame the host keeps a [`FrameNote`], a few numbers
//! it has anyway; the header comes from the sink, which has its copy until the frame ends.
//!
//! The order is for an application that cuts the detail (Bale keeps 240 printable characters): the
//! reason and its place, the frame type and show flags, `primary_ref_frame`, RefValid and
//! `ref_frame_idx` first; the counts, the sizes, film grain, the sequence and the slots behind them.

use std::fmt::Write as _;

use rav1g_parse::rav1d::include::dav1d::headers::{Rav1dFrameHeader, Rav1dFrameType, Rav1dSequenceHeader};
use rav1g_parse::rav1d::parse::{ParseError, ParseFailure, ParseSlot};
use rav1g_parse::sink::{FrameFailure, TileShortage};

use super::pool::{Kind, TakeFailure};

/// What the report says of the sequence: kept at each sequence header.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct SequenceNote {
    pub max_width: i32,
    pub max_height: i32,
    pub still_picture: bool,
    pub reduced_still_picture_header: bool,
    /// 128x128 superblocks.
    pub sb128: bool,
    /// The operating point the decoder decodes, the sequence's count of them, and its idc.
    pub operating_point: usize,
    pub operating_points: u8,
    pub operating_point_idc: u16,
}

impl SequenceNote {
    pub(super) fn of(seq: &Rav1dSequenceHeader, operating_point: usize) -> SequenceNote {
        SequenceNote {
            max_width: seq.max_width,
            max_height: seq.max_height,
            still_picture: seq.still_picture != 0,
            reduced_still_picture_header: seq.reduced_still_picture_header != 0,
            sb128: seq.sb128 != 0,
            operating_point,
            operating_points: seq.num_operating_points,
            operating_point_idc: seq.operating_points[operating_point.min(31)].idc,
        }
    }
}

/// The numbers of a frame for its report, taken at its begin.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct FrameNote {
    /// The decode calls since the decoder was created, and since the last flush (the call of this
    /// frame counted); the flushes so far.
    pub units: u64,
    pub units_since_flush: u64,
    pub flushes: u64,
    /// The frames begun since the last flush, this one counted.
    pub frames_since_flush: u64,
    pub seq: SequenceNote,
}

/// A reference of the frame (`ref_frame_idx[i]`) as the host has it: the frame description it took.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct HostRef {
    pub order_hint: u32,
    pub width: i32,
    pub height: i32,
    /// The description has a frame buffer (or takes it when its frame is recorded).
    pub has_buffer: bool,
    /// The frame of the description failed (its mark).
    pub failed: bool,
    /// Its film grain parameters are those of the frame but for the seed: what `update_grain` 0 loads.
    pub grain_same: bool,
}

/// The names of the references, by the index of `ref_frame_idx`.
const REF_NAMES: [&str; 7] = ["LAST", "LAST2", "LAST3", "GOLDEN", "BWDREF", "ALTREF2", "ALTREF"];

fn frame_type(kind: Rav1dFrameType) -> &'static str {
    match kind {
        Rav1dFrameType::Key => "KEY_FRAME",
        Rav1dFrameType::Inter => "INTER_FRAME",
        Rav1dFrameType::Intra => "INTRA_ONLY_FRAME",
        Rav1dFrameType::Switch => "SWITCH_FRAME",
    }
}

/// The superblock of a 4x4 position: (row, column).
fn superblock(sb128: bool, x4: i32, y4: i32) -> (i32, i32) {
    let shift = if sb128 { 5 } else { 4 };
    (y4 >> shift, x4 >> shift)
}

/// The reason and where: the parser's first error, or what a tile of the sink ran out of.
fn reason(
    out: &mut String,
    parse: Option<ParseFailure>,
    shortage: Option<TileShortage>,
    pool: Option<(Kind, TakeFailure)>,
    sb128: bool,
) {
    let write_shortage = |out: &mut String, shortage: TileShortage| {
        let (row, col) = superblock(sb128, shortage.x4, shortage.y4);
        let _ = write!(
            out,
            "sink_{} tile {} sb ({row},{col}) 4x4 ({},{})",
            shortage.shortage.name(),
            shortage.tile,
            shortage.x4,
            shortage.y4
        );
        match pool {
            Some((kind, why)) => {
                let _ = write!(out, ", {} pool: {}", kind.name(), why.name());
            }
            None => out.push_str(", the pool gave a piece without room"),
        }
    };
    match (parse, shortage) {
        // The sink knows what it ran out of: that comes first.
        (None | Some(ParseFailure { error: ParseError::SinkNoRoom, .. }), Some(shortage)) => {
            write_shortage(out, shortage)
        }
        (Some(failure), shortage) => {
            out.push_str(failure.error.name());
            if let ParseError::Reference(n) = failure.error {
                let _ = write!(out, " {}", REF_NAMES[usize::from(n).min(6)]);
            }
            match failure.place {
                Some(place) if failure.error == ParseError::TileSize => {
                    let _ = write!(out, " tile {}", place.tile);
                }
                Some(place) => {
                    let (row, col) = superblock(sb128, i32::from(place.x4), i32::from(place.y4));
                    let _ = write!(out, " tile {} sb ({row},{col}) 4x4 ({},{})", place.tile, place.x4, place.y4);
                }
                None => out.push_str(" (frame)"),
            }
            if let Some(shortage) = shortage {
                out.push_str(", and ");
                write_shortage(out, shortage);
            }
        }
        (None, None) => out.push_str("unknown (the sink failed the frame and says no reason)"),
    }
}

/// ` i:x` for each item, with a run of equal items as ` i-j:x`.
fn runs(out: &mut String, items: impl Iterator<Item = String>) {
    let items: Vec<String> = items.collect();
    let mut first = 0;
    while first < items.len() {
        let last = (first..items.len()).take_while(|&i| items[i] == items[first]).last().unwrap_or(first);
        if last == first {
            let _ = write!(out, " {first}:{}", items[first]);
        } else {
            let _ = write!(out, " {first}-{last}:{}", items[first]);
        }
        first = last + 1;
    }
}

/// The text of the report (without "PARSE FAILED "). `frame_number`: the frame's number in the
/// decoder's count (that of its `MEMORY` lines); `refs`: the references of the frame as the host has
/// them, by the index of `ref_frame_idx` (none: an empty slot).
pub(super) fn report(
    failure: &FrameFailure<'_>,
    note: &FrameNote,
    frame_number: i64,
    refs: &[Option<HostRef>; 7],
    pool: Option<(Kind, TakeFailure)>,
) -> String {
    let hdr: &Rav1dFrameHeader = failure.hdr;
    let slots: &[ParseSlot; 8] = failure.slots;
    let seq = &note.seq;
    let mut out = String::with_capacity(768);
    reason(&mut out, failure.parse, failure.shortage, pool, seq.sb128);
    let inter = matches!(hdr.frame_type, Rav1dFrameType::Inter | Rav1dFrameType::Switch);
    let _ = write!(
        out,
        "; {} show_frame={} showable_frame={} show_existing_frame={} primary_ref_frame={} RefValid=",
        frame_type(hdr.frame_type),
        hdr.show_frame,
        hdr.showable_frame,
        hdr.show_existing_frame,
        hdr.primary_ref_frame
    );
    for slot in slots {
        out.push(if slot.valid { '1' } else { '0' });
    }
    out.push_str(" ref_frame_idx=");
    if inter {
        for (i, &slot) in hdr.refidx.iter().enumerate() {
            let _ = write!(out, "{}{slot}", if i == 0 { "" } else { "," });
        }
    } else {
        out.push('-');
    }
    let _ = write!(
        out,
        "; frame={frame_number} unit={} units_since_flush={} frames_since_flush={} flushes={}",
        note.units, note.units_since_flush, note.frames_since_flush, note.flushes
    );
    let _ = write!(
        out,
        "; refresh_frame_flags=0x{:02x} error_resilient_mode={} frame_refs_short_signaling={} order_hint={}",
        hdr.refresh_frame_flags, hdr.error_resilient_mode, hdr.frame_ref_short_signaling, hdr.frame_offset
    );
    let _ = write!(
        out,
        "; size={}x{} upscaled={} render={}x{} use_superres={} tiles={}x{}",
        hdr.size.width[0],
        hdr.size.height,
        hdr.size.width[1],
        hdr.size.render_width,
        hdr.size.render_height,
        u8::from(hdr.size.super_res.enabled),
        hdr.tiling.cols,
        hdr.tiling.rows
    );
    let _ = write!(out, "; apply_grain={} update_grain={}", hdr.film_grain.present, hdr.film_grain.update);
    if hdr.film_grain.present != 0 && hdr.film_grain.update == 0 {
        // rav1d keeps the parameters it loaded, not film_grain_params_ref_idx: the reference whose
        // parameters they are.
        match refs.iter().position(|reference| reference.is_some_and(|reference| reference.grain_same)) {
            Some(i) => {
                let _ = write!(out, " film_grain_params_ref_idx~{}", hdr.refidx[i]);
            }
            None => out.push_str(" film_grain_params_ref_idx=?"),
        }
    }
    let _ = write!(
        out,
        "; seq max={}x{} still_picture={} reduced_still_picture_header={} op={}/{} idc=0x{:x}",
        seq.max_width,
        seq.max_height,
        u8::from(seq.still_picture),
        u8::from(seq.reduced_still_picture_header),
        seq.operating_point,
        seq.operating_points,
        seq.operating_point_idc
    );
    // The slots as the parser had them: V RefValid (- not), the order hint and size of the slot's frame,
    // ! a frame whose parse failed; "none" without a frame. A run of equal slots is written once.
    out.push_str("; slots");
    runs(
        &mut out,
        slots.iter().map(|slot| {
            let valid = if slot.valid { 'V' } else { '-' };
            if slot.picture {
                format!(
                    "{valid}{}@{}x{}{}",
                    slot.order_hint,
                    slot.width,
                    slot.height,
                    if slot.failed { "!" } else { "" }
                )
            } else {
                format!("{valid}none")
            }
        }),
    );
    // The references as the host has them (its map, or what the frame took), by the index of
    // ref_frame_idx: the order hint and size of the frame, "nobuf" without a frame buffer, "FAILED" for a
    // frame that failed, "empty" for none.
    if inter {
        out.push_str("; host refs");
        runs(
            &mut out,
            refs.iter().map(|reference| match reference {
                Some(reference) => format!(
                    "{}@{}x{}{}{}",
                    reference.order_hint,
                    reference.width,
                    reference.height,
                    if reference.has_buffer { "" } else { " nobuf" },
                    if reference.failed { " FAILED" } else { "" }
                ),
                None => "empty".to_string(),
            }),
        );
    }
    if let Some(failure) = failure.parse {
        let _ = write!(out, "; {}", failure.error.text());
    }
    out
}

#[cfg(test)]
mod tests {
    use rav1g_parse::rav1d::parse::{ParsePlace, ParseSlot};
    use rav1g_parse::sink::SinkShortage;

    use super::*;

    /// The detail a decode call returns, as Bale keeps it: the first 240 characters.
    fn detail_cut(text: &str) -> String {
        format!("Failed to decode tile data: {text}").chars().take(240).collect()
    }

    fn header(kind: Rav1dFrameType) -> Rav1dFrameHeader {
        let mut hdr = Rav1dFrameHeader {
            frame_type: kind,
            show_frame: 1,
            primary_ref_frame: 0,
            refresh_frame_flags: 0x10,
            refidx: [0, 1, 2, 3, 4, 5, 6],
            ..Default::default()
        };
        hdr.size.width = [1920, 1920];
        hdr.size.height = 1080;
        hdr.size.render_width = 1920;
        hdr.size.render_height = 1080;
        hdr.tiling.cols = 1;
        hdr.tiling.rows = 1;
        hdr.film_grain.present = 1;
        hdr
    }

    fn slots() -> [ParseSlot; 8] {
        let mut slots =
            [ParseSlot { valid: true, picture: true, order_hint: 4, width: 1920, height: 1080, failed: false }; 8];
        slots[7].valid = false;
        slots[7].picture = false;
        slots
    }

    fn note() -> FrameNote {
        FrameNote {
            units: 7,
            units_since_flush: 2,
            flushes: 1,
            frames_since_flush: 2,
            seq: SequenceNote { max_width: 1920, max_height: 1080, ..Default::default() },
        }
    }

    #[test]
    fn the_reason_frame_type_flags_primary_ref_and_ref_validity_are_in_the_first_240_characters() {
        let hdr = header(Rav1dFrameType::Inter);
        let slots = slots();
        let failure = FrameFailure {
            parse: Some(ParseFailure {
                error: ParseError::SymbolOverread,
                place: Some(ParsePlace { tile: 0, x4: 16 * 12, y4: 16 * 3 }),
            }),
            shortage: None,
            hdr: &hdr,
            slots: &slots,
        };
        let refs =
            [Some(HostRef { order_hint: 4, width: 1920, height: 1080, has_buffer: true, ..Default::default() }); 7];
        let text = report(&failure, &note(), 41, &refs, None);
        let cut = detail_cut(&text);
        for part in [
            "symbol_overread tile 0 sb (3,12)",
            "INTER_FRAME show_frame=1 showable_frame=0 show_existing_frame=0",
            "primary_ref_frame=0",
            "RefValid=11111110",
            "ref_frame_idx=0,1,2,3,4,5,6",
        ] {
            assert!(cut.contains(part), "{part:?} is not in the first 240 characters: {cut}");
        }
        for part in [
            "frame=41 unit=7 units_since_flush=2 frames_since_flush=2 flushes=1",
            "refresh_frame_flags=0x10",
            "size=1920x1080 upscaled=1920 render=1920x1080 use_superres=0 tiles=1x1",
            "apply_grain=1 update_grain=0 film_grain_params_ref_idx=?",
            "seq max=1920x1080 still_picture=0 reduced_still_picture_header=0 op=0/0",
            "slots 0-6:V4@1920x1080 7:-none",
            "host refs 0-6:4@1920x1080;",
            "the symbol decoder read past the end of the tile data",
            "the symbol decoder read past the end of the tile data",
        ] {
            assert!(text.contains(part), "{part:?} is not in the report: {text}");
        }
        assert!(text.len() < 800, "one line of a few hundred characters: {} {text}", text.len());
    }

    #[test]
    fn a_tile_that_ran_out_names_the_pool_and_why_before_the_parser_s_error() {
        let hdr = header(Rav1dFrameType::Key);
        let slots = slots();
        let failure = FrameFailure {
            parse: Some(ParseFailure {
                error: ParseError::SinkNoRoom,
                place: Some(ParsePlace { tile: 1, x4: 40, y4: 8 }),
            }),
            shortage: Some(TileShortage { tile: 1, shortage: SinkShortage::Coefs, x4: 40, y4: 8 }),
            hdr: &hdr,
            slots: &slots,
        };
        let text = report(&failure, &note(), 3, &[None; 7], Some((Kind::Coefs, TakeFailure::Refused)));
        assert!(
            text.starts_with(
                "sink_coefs tile 1 sb (0,2) 4x4 (40,8), coefficient pool: refused (could not grow); KEY_FRAME"
            ),
            "{text}"
        );
        assert!(text.contains("ref_frame_idx=-"), "an intra frame has no references: {text}");
        assert!(!text.contains("host refs"), "{text}");
        // A frame the sink failed with a parse that was good.
        let failure = FrameFailure {
            parse: None,
            shortage: Some(TileShortage { tile: 0, shortage: SinkShortage::ModeInfo, x4: 0, y4: 64 }),
            hdr: &hdr,
            slots: &slots,
        };
        let text = report(&failure, &note(), 3, &[None; 7], Some((Kind::ModeInfo, TakeFailure::NothingLeft)));
        assert!(
            text.starts_with("sink_mode_info tile 0 sb (4,0) 4x4 (0,64), mode info pool: the tile has taken"),
            "{text}"
        );
    }

    #[test]
    fn a_reference_that_failed_and_a_tile_size() {
        let hdr = header(Rav1dFrameType::Inter);
        let slots = slots();
        let failure = FrameFailure {
            parse: Some(ParseFailure { error: ParseError::Reference(3), place: None }),
            shortage: None,
            hdr: &hdr,
            slots: &slots,
        };
        let mut refs = [Some(HostRef::default()); 7];
        refs[3] = Some(HostRef { failed: true, grain_same: true, ..Default::default() });
        let text = report(&failure, &note(), 9, &refs, None);
        assert!(text.starts_with("reference_failed GOLDEN (frame); INTER_FRAME"), "{text}");
        assert!(text.contains("host refs 0-2:0@0x0 nobuf 3:0@0x0 nobuf FAILED 4-6:0@0x0 nobuf;"), "{text}");
        assert!(text.contains("film_grain_params_ref_idx~3"), "{text}");
        let failure = FrameFailure {
            parse: Some(ParseFailure {
                error: ParseError::TileSize,
                place: Some(ParsePlace { tile: 5, x4: 0, y4: 0 }),
            }),
            shortage: None,
            hdr: &hdr,
            slots: &slots,
        };
        assert!(report(&failure, &note(), 9, &refs, None).starts_with("tile_size tile 5; "));
    }
}
