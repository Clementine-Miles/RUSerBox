use super::*;
use crate::Underline;

fn terminal(rows: usize, columns: usize) -> Terminal {
    Terminal::new(Dimensions::new(rows, columns).unwrap())
}

fn feed(terminal: &mut Terminal, bytes: &[u8]) {
    terminal.feed(bytes, |_| {});
}

fn row(terminal: &Terminal, index: usize) -> Vec<&str> {
    terminal
        .screen()
        .row(index)
        .unwrap()
        .iter()
        .map(|cell| cell.text())
        .collect()
}

#[test]
fn validates_grid_resource_limits() {
    assert!(Dimensions::new(0, 80).is_none());
    assert!(Dimensions::new(1, 513).is_none());
    assert!(Dimensions::new(512, 257).is_none());
    assert!(Dimensions::new(512, 256).is_some());
    assert!(Dimensions::new(usize::MAX, usize::MAX).is_none());
}

#[test]
fn handles_print_wrap_line_feed_and_cursor_queries_in_order() {
    let mut terminal = terminal(3, 4);
    let mut replies = Vec::new();
    terminal.feed(b"ABCD\x1b[6nE\rZ\nT\x1b[5n\x1b[6n", |event| {
        if let TerminalEvent::Reply(bytes) = event {
            replies.push(bytes.to_vec());
        }
    });

    assert_eq!(row(&terminal, 0), ["A", "B", "C", "D"]);
    assert_eq!(row(&terminal, 1), ["Z", "", "", ""]);
    assert_eq!(row(&terminal, 2), ["", "T", "", ""]);
    assert_eq!(
        replies,
        [
            b"\x1b[1;4R".to_vec(),
            b"\x1b[0n".to_vec(),
            b"\x1b[3;3R".to_vec()
        ]
    );
}

#[test]
fn alternate_screen_clears_inherits_cursor_and_restores_normal_state() {
    let mut terminal = terminal(2, 8);
    feed(&mut terminal, b"normal\x1b[31m\x1b[?1049h");
    assert!(terminal.alternate_screen());
    assert_eq!(terminal.screen().cursor(), Cursor { row: 0, column: 6 });
    assert_eq!(row(&terminal, 0), ["", "", "", "", "", "", "", ""]);

    feed(&mut terminal, b"\x1b[H\x1b[32malt");
    assert_eq!(row(&terminal, 0), ["a", "l", "t", "", "", "", "", ""]);
    feed(&mut terminal, b"\x1b[?1049l!");
    assert!(!terminal.alternate_screen());
    assert_eq!(row(&terminal, 0), ["n", "o", "r", "m", "a", "l", "!", ""]);
    assert_eq!(
        terminal.screen().row(0).unwrap()[6].rendition().foreground,
        Color::Indexed(1)
    );
    assert_eq!(terminal.take_damage(), [0, 1]);

    feed(&mut terminal, b"\x1b[?1049h");
    assert_eq!(row(&terminal, 0), ["", "", "", "", "", "", "", ""]);
}

#[test]
fn applies_and_resets_sgr_attributes_without_changing_existing_cells() {
    let mut terminal = terminal(1, 4);
    feed(
        &mut terminal,
        b"\x1b[1;3;4:3;38:2::11:22:33;48;5;95;58:5:15mA\x1b[22;23;24;59mB\x1b[mC",
    );
    let cells = terminal.screen().row(0).unwrap();
    assert_eq!(
        cells[0].rendition(),
        Rendition {
            foreground: Color::Rgb(11, 22, 33),
            background: Color::Indexed(95),
            underline_color: Color::Indexed(15),
            underline: Underline::Curly,
            bold: true,
            italic: true,
            ..Rendition::default()
        }
    );
    assert_eq!(
        cells[1].rendition(),
        Rendition {
            foreground: Color::Rgb(11, 22, 33),
            background: Color::Indexed(95),
            ..Rendition::default()
        }
    );
    assert_eq!(cells[2].rendition(), Rendition::default());
}

#[test]
fn stores_cjk_combining_and_emoji_zwj_clusters_in_logical_cells() {
    let mut terminal = terminal(2, 8);
    let bytes = "中e\u{301}👩\u{200d}🔧Z".as_bytes();
    for chunk in bytes.chunks(1) {
        feed(&mut terminal, chunk);
    }
    let cells = terminal.screen().row(0).unwrap();
    assert_eq!(
        row(&terminal, 0),
        ["中", "", "e\u{301}", "👩\u{200d}🔧", "", "Z", "", ""]
    );
    assert_eq!(
        cells.iter().map(|cell| cell.width()).collect::<Vec<_>>(),
        [2, 0, 1, 2, 0, 1, 1, 1]
    );
}

#[test]
fn clears_both_parts_of_a_wide_cell_when_either_part_is_erased_or_replaced() {
    let mut terminal = terminal(2, 4);
    feed(&mut terminal, "中中".as_bytes());
    feed(&mut terminal, b"\x1b[2GX\x1b[4G\x1b[X");
    assert_eq!(row(&terminal, 0), ["", "X", "", ""]);
    assert!(
        terminal
            .screen()
            .row(0)
            .unwrap()
            .iter()
            .all(|cell| cell.width() == 1)
    );
}

#[test]
fn a_variation_selector_can_expand_a_cluster_without_overwriting_the_next_row() {
    let mut terminal = terminal(2, 4);
    feed(&mut terminal, "abc❤\u{fe0f}".as_bytes());
    assert_eq!(row(&terminal, 0), ["a", "b", "c", ""]);
    assert_eq!(row(&terminal, 1), ["❤\u{fe0f}", "", "", ""]);
    assert_eq!(terminal.screen().row(1).unwrap()[0].width(), 2);

    feed(&mut terminal, "\x1b[2;4H❤\u{fe0f}".as_bytes());
    assert_eq!(row(&terminal, 0), ["❤\u{fe0f}", "", "", ""]);
    assert_eq!(row(&terminal, 1), ["❤\u{fe0f}", "", "", ""]);

    let mut narrow = Terminal::new(Dimensions::new(1, 1).unwrap());
    feed(&mut narrow, "❤\u{fe0f}".as_bytes());
    assert_eq!(row(&narrow, 0), ["❤\u{fe0f}"]);
}

#[test]
fn combining_clusters_are_bounded_even_with_a_long_mark_run() {
    let mut terminal = terminal(1, 2);
    let input = format!("e{}Z", "\u{301}".repeat(500));
    feed(&mut terminal, input.as_bytes());
    assert_eq!(row(&terminal, 0)[0].len(), 63);
    assert_eq!(row(&terminal, 0)[1], "Z");
}

#[test]
fn scrolls_only_between_margins_and_reports_origin_relative_position() {
    let mut terminal = terminal(4, 4);
    let mut replies = Vec::new();
    terminal.feed(
        b"top\x1b[4Hlast\x1b[2;3r\x1b[?6hA\r\nB\r\nC\x1b[6n\x1bP$qr\x1b\\",
        |event| {
            if let TerminalEvent::Reply(bytes) = event {
                replies.push(bytes.to_vec());
            }
        },
    );
    assert_eq!(row(&terminal, 0), ["t", "o", "p", ""]);
    assert_eq!(row(&terminal, 1), ["B", "", "", ""]);
    assert_eq!(row(&terminal, 2), ["C", "", "", ""]);
    assert_eq!(row(&terminal, 3), ["l", "a", "s", "t"]);
    assert_eq!(
        replies,
        [b"\x1b[2;2R".to_vec(), b"\x1bP1$r2;3r\x1b\\".to_vec()]
    );
}

#[test]
fn produces_only_supported_host_events_and_tracks_cursor_damage() {
    let mut terminal = terminal(3, 4);
    assert_eq!(terminal.take_damage(), [0, 1, 2]);
    assert!(terminal.take_damage().is_empty());
    let mut events = Vec::<String>::new();
    terminal.feed(
        b"\x1b[?1;2004h\x1b=\x1b[?25l\x1b]52;c;ignored\x07\x1b]2;title\x07\x07\x1b[3H",
        |event| match event {
            TerminalEvent::Title(title) => events.push(title.to_owned()),
            TerminalEvent::Bell => events.push(String::from("bell")),
            TerminalEvent::Reply(_) => panic!("unexpected protocol reply"),
        },
    );
    assert_eq!(events, ["title", "bell"]);
    assert!(terminal.modes().application_cursor);
    assert!(terminal.modes().application_keypad);
    assert!(terminal.modes().bracketed_paste);
    assert!(!terminal.modes().cursor_visible);
    assert_eq!(terminal.take_damage(), [0, 2]);
}

#[test]
fn synchronized_batches_keep_dirty_rows_and_continue_replying() {
    let mut terminal = terminal(2, 4);
    terminal.take_damage();
    let mut replies = Vec::new();
    terminal.feed(b"\x1b[?2026hA\x1b[?2026$p\x1b[6n", |event| {
        if let TerminalEvent::Reply(bytes) = event {
            replies.push(bytes.to_vec());
        }
    });
    assert_eq!(replies, [b"\x1b[?2026;1$y".to_vec(), b"\x1b[1;2R".to_vec()]);
    assert!(terminal.take_damage().is_empty());
    feed(&mut terminal, b"\x1b[?2026l");
    assert_eq!(terminal.take_damage(), [0]);
    assert_eq!(row(&terminal, 0)[0], "A");
    assert_eq!(terminal.synchronized_update_remaining(), None);
}

#[test]
fn synchronized_update_timer_and_stream_end_release_stalled_batches() {
    let mut terminal = terminal(2, 4);
    terminal.take_damage();
    feed(&mut terminal, b"\x1bP=1s\x1b\\A");
    terminal.advance_time(Duration::from_millis(900));
    feed(&mut terminal, b"\x1b[?2026hB");
    assert_eq!(
        terminal.synchronized_update_remaining(),
        Some(Duration::from_millis(100))
    );
    assert!(terminal.take_damage().is_empty());
    terminal.advance_time(Duration::from_millis(100));
    assert_eq!(terminal.take_damage(), [0]);

    feed(&mut terminal, b"\x1b[?2026hC");
    terminal.finish(|_| {});
    assert_eq!(terminal.take_damage(), [0]);
}

#[test]
fn scrollback_keeps_scrolled_normal_rows_and_excludes_alternate_output() {
    let mut terminal = terminal(3, 4);
    feed(&mut terminal, "top\x1b[2;3r\x1b[?6h中\r\nB\r\nC".as_bytes());
    assert_eq!(terminal.screen().scrollback_rows(), 1);
    let history = terminal.screen().scrollback_row(0).unwrap();
    assert_eq!(
        (history[0].text(), history[0].width(), history[1].width()),
        ("中", 2, 0)
    );
    assert_eq!(row(&terminal, 0), ["t", "o", "p", ""]);

    feed(&mut terminal, b"\x1b[?1049h\r\nA\r\nB\r\nC\x1b[3J");
    assert_eq!(terminal.screen().scrollback_rows(), 0);
    feed(&mut terminal, b"\x1b[?1049l");
    assert_eq!(terminal.screen().scrollback_rows(), 1);
    feed(&mut terminal, b"\x1b[3J");
    assert_eq!(terminal.screen().scrollback_rows(), 0);
    assert_eq!(row(&terminal, 0), ["t", "o", "p", ""]);
}

#[test]
fn scrollback_evicts_oldest_rows_at_the_cell_budget() {
    let mut terminal = terminal(1, 512);
    feed(&mut terminal, b"old\r\n");
    for _ in 0..255 {
        feed(&mut terminal, b"new\r\n");
    }
    assert_eq!(terminal.screen().scrollback_rows(), 256);
    assert_eq!(terminal.screen().scrollback_row(0).unwrap()[0].text(), "o");
    feed(&mut terminal, b"last\r\n");
    assert_eq!(terminal.screen().scrollback_rows(), 256);
    assert_eq!(terminal.screen().scrollback_row(0).unwrap()[0].text(), "n");
    assert_eq!(
        terminal.screen().scrollback_row(255).unwrap()[0].text(),
        "l"
    );
}

#[test]
fn reflows_soft_lines_without_joining_hard_breaks_or_splitting_wide_cells() {
    let mut terminal = terminal(4, 5);
    feed(&mut terminal, "abc中def\r\nx".as_bytes());
    terminal.resize(Dimensions::new(4, 4).unwrap());

    assert_eq!(row(&terminal, 0), ["a", "b", "c", ""]);
    assert_eq!(row(&terminal, 1), ["中", "", "d", "e"]);
    assert_eq!(terminal.screen().row(1).unwrap()[1].width(), 0);
    assert_eq!(row(&terminal, 2), ["f", "", "", ""]);
    assert_eq!(row(&terminal, 3), ["x", "", "", ""]);
    assert_eq!(terminal.take_damage(), [0, 1, 2, 3]);

    terminal.resize(Dimensions::new(4, 8).unwrap());
    assert_eq!(row(&terminal, 0), ["a", "b", "c", "中", "", "d", "e", "f"]);
    assert_eq!(row(&terminal, 1)[0], "x");
    assert_eq!(terminal.screen().cursor(), Cursor { row: 1, column: 1 });
}

#[test]
fn reflows_scrollback_with_the_visible_text_and_follows_the_cursor() {
    let mut terminal = terminal(2, 4);
    feed(&mut terminal, b"0123456789");
    terminal.resize(Dimensions::new(2, 3).unwrap());
    let screen = terminal.screen();
    assert_eq!(screen.scrollback_rows(), 2);
    assert_eq!(screen.scrollback_row(0).unwrap()[0].text(), "0");
    assert_eq!(screen.scrollback_row(1).unwrap()[0].text(), "3");
    assert_eq!(row(&terminal, 0), ["6", "7", "8"]);
    assert_eq!(row(&terminal, 1), ["9", "", ""]);

    terminal.resize(Dimensions::new(3, 6).unwrap());
    assert_eq!(terminal.screen().scrollback_rows(), 0);
    assert_eq!(row(&terminal, 0), ["0", "1", "2", "3", "4", "5"]);
    assert_eq!(row(&terminal, 1), ["6", "7", "8", "9", "", ""]);
    assert_eq!(terminal.screen().cursor(), Cursor { row: 1, column: 4 });
}

#[test]
fn crops_alternate_screen_and_maps_the_saved_normal_cursor() {
    let mut terminal = terminal(3, 3);
    feed(&mut terminal, "abc\x1b[?1049h\x1b[HA中".as_bytes());
    terminal.resize(Dimensions::new(3, 2).unwrap());
    assert_eq!(row(&terminal, 0), ["A", ""]);
    assert_eq!(terminal.screen().row(0).unwrap()[1].width(), 1);
    assert_eq!(terminal.screen().scrollback_rows(), 0);

    feed(&mut terminal, b"\x1b[?1049ld");
    assert_eq!(row(&terminal, 0), ["a", "b"]);
    assert_eq!(row(&terminal, 1), ["c", "d"]);
}

#[test]
fn preserves_the_pending_character_and_restores_glyph_width() {
    let mut terminal = terminal(3, 1);
    feed(&mut terminal, "中".as_bytes());
    terminal.resize(Dimensions::new(3, 4).unwrap());
    feed(&mut terminal, "e".as_bytes());
    terminal.resize(Dimensions::new(3, 5).unwrap());
    feed(&mut terminal, "\u{301}F".as_bytes());
    assert_eq!(row(&terminal, 0), ["中", "", "e\u{301}", "F", ""]);
    assert_eq!(terminal.screen().row(0).unwrap()[0].width(), 2);
    assert_eq!(terminal.screen().cursor(), Cursor { row: 0, column: 4 });
}

#[test]
fn reflow_remains_bounded_when_a_wide_history_becomes_narrow() {
    let mut terminal = terminal(2, 512);
    feed(&mut terminal, &vec![b'a'; 512 * 20]);
    feed(&mut terminal, b"!");
    terminal.resize(Dimensions::new(2, 1).unwrap());
    assert_eq!(terminal.screen().scrollback_rows(), 4096);
    assert_eq!(
        terminal.screen().scrollback_row(4095).unwrap()[0].text(),
        "a"
    );
    assert_eq!(row(&terminal, 0), ["!"]);
    assert_eq!(terminal.screen().cursor(), Cursor { row: 1, column: 0 });
}

#[test]
fn draws_dec_special_graphics_in_single_cells_and_restores_ascii_designation() {
    let mut terminal = terminal(1, 9);
    for byte in b"\x1b(0lqkxmvwj\x1b(Bq" {
        feed(&mut terminal, std::slice::from_ref(byte));
    }

    assert_eq!(
        row(&terminal, 0),
        ["┌", "─", "┐", "│", "└", "┴", "┬", "┘", "q"]
    );
    assert!(
        terminal
            .screen()
            .row(0)
            .unwrap()
            .iter()
            .all(|cell| cell.width() == 1)
    );
}

#[test]
fn supports_locking_and_single_shifts_without_consuming_non_ascii() {
    let mut terminal = terminal(1, 14);
    feed(
        &mut terminal,
        b"\x1b)0\x1b*0\x1b+0q\x0eq\x0fq\x1bnx\x0fx\x1box\x0f\x1bN",
    );
    feed(&mut terminal, "中qq".as_bytes());
    feed(&mut terminal, b"\x1bOxx");

    assert_eq!(
        row(&terminal, 0),
        [
            "q", "─", "q", "│", "x", "│", "中", "", "─", "q", "│", "x", "", ""
        ]
    );
}

#[test]
fn restores_saved_character_sets_and_clears_designations_on_reset() {
    let mut terminal = terminal(1, 4);
    feed(&mut terminal, b"\x1b)0\x0e\x1b7\x1b)B\x0fq\x1b8q");
    assert_eq!(row(&terminal, 0), ["─", "", "", ""]);

    feed(&mut terminal, b"\x1b[?1049h\x1b)B\x0fq\x1b[?1049lq");
    assert_eq!(row(&terminal, 0), ["─", "─", "", ""]);
    feed(&mut terminal, b"\x1bc\x0eq");
    assert_eq!(row(&terminal, 0), ["q", "", "", ""]);
}

#[test]
fn cursor_style_changes_damage_the_cursor_row_and_match_status_queries() {
    let mut terminal = terminal(3, 4);
    feed(&mut terminal, b"\x1b[2;2H");
    terminal.take_damage();
    let mut replies = Vec::new();

    // Cursor Style in foot 1.28.0 csi.c and dcs.c. The default format is steady block.
    for (sequence, shape, blink, status) in [
        (b"\x1b[1 q".as_slice(), CursorShape::Block, true, 1),
        (b"\x1b[2 q", CursorShape::Block, false, 2),
        (b"\x1b[3 q", CursorShape::Underline, true, 3),
        (b"\x1b[4 q", CursorShape::Underline, false, 4),
        (b"\x1b[5 q", CursorShape::Bar, true, 5),
        (b"\x1b[6 q", CursorShape::Bar, false, 6),
        (b"\x1b[0 q", CursorShape::Block, false, 2),
    ] {
        for byte in sequence {
            feed(&mut terminal, std::slice::from_ref(byte));
        }
        terminal.feed(b"\x1bP$q q\x1b\\", |event| {
            if let TerminalEvent::Reply(reply) = event {
                replies.push(reply.to_vec());
            }
        });
        assert_eq!(terminal.modes().cursor_style, CursorStyle { shape, blink });
        assert_eq!(terminal.screen().cursor(), Cursor { row: 1, column: 1 });
        assert_eq!(terminal.take_damage(), [1]);
        assert_eq!(
            replies.pop().unwrap(),
            format!("\x1bP1$r{status} q\x1b\\").as_bytes(),
        );
    }

    feed(&mut terminal, b"\x1b[ q\x1b[7 q\x1b[5q");
    assert_eq!(terminal.modes().cursor_style, CursorStyle::default());
    assert!(terminal.take_damage().is_empty());
}

#[test]
fn cursor_style_and_dec_blink_are_independent_and_visibility_has_a_mode_report() {
    let mut terminal = terminal(2, 4);
    terminal.take_damage();
    feed(&mut terminal, b"\x1b[6 q");
    assert_eq!(terminal.take_damage(), [0]);
    feed(&mut terminal, b"\x1b[?12h\x1b[?25l");
    assert_eq!(
        terminal.modes().cursor_style,
        CursorStyle {
            shape: CursorShape::Bar,
            blink: true
        },
    );
    assert!(!terminal.modes().cursor_visible);
    assert_eq!(terminal.take_damage(), [0]);

    let mut replies = Vec::new();
    terminal.feed(
        b"\x1b[?12$p\x1b[?25$p\x1bP$q q\x1b\\\x1b[5 q\x1b[?12l\x1b[?25h\x1b[?12$p\x1b[?25$p",
        |event| {
            if let TerminalEvent::Reply(reply) = event {
                replies.push(reply.to_vec());
            }
        },
    );
    assert_eq!(
        replies,
        [
            b"\x1b[?12;1$y".to_vec(),
            b"\x1b[?25;2$y".to_vec(),
            b"\x1bP1$r6 q\x1b\\".to_vec(),
            b"\x1b[?12;2$y".to_vec(),
            b"\x1b[?25;1$y".to_vec(),
        ]
    );
    assert!(terminal.modes().cursor_style.blink);
    assert!(terminal.modes().cursor_visible);
    feed(&mut terminal, b"\x1b[?12h\x1b[?25l\x1bc");
    assert_eq!(terminal.modes(), Modes::default());
}

#[test]
fn synchronized_updates_defer_cursor_damage_but_send_style_replies_immediately() {
    let mut terminal = terminal(1, 4);
    terminal.take_damage();
    let mut replies = Vec::new();
    terminal.feed(b"\x1b[?2026h\x1b[4 q\x1bP$q q\x1b\\", |event| {
        if let TerminalEvent::Reply(reply) = event {
            replies.push(reply.to_vec());
        }
    });
    assert_eq!(replies, [b"\x1bP1$r4 q\x1b\\".to_vec()]);
    assert!(terminal.take_damage().is_empty());
    feed(&mut terminal, b"\x1b[?2026l");
    assert_eq!(terminal.take_damage(), [0]);
}
