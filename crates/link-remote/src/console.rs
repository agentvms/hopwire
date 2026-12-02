// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Windows console mode flags and the pure functions that turn the saved modes into raw ones and back, so the arithmetic is tested on every
//! platform. The Windows terminal code (`term`) applies them with `SetConsoleMode`; nothing here calls the system.

/// Input mode: Ctrl-C is handled by the console (ends the program) instead of arriving as the byte 0x03.
pub const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
/// Input mode: the console collects a whole line (with editing) before a read returns.
pub const ENABLE_LINE_INPUT: u32 = 0x0002;
/// Input mode: the console echoes what is typed.
pub const ENABLE_ECHO_INPUT: u32 = 0x0004;
/// Input mode: window size changes arrive as input records (not wanted: the shell polls the size).
pub const ENABLE_WINDOW_INPUT: u32 = 0x0008;
/// Input mode: the mouse arrives as input records (not wanted).
pub const ENABLE_MOUSE_INPUT: u32 = 0x0010;
/// Input mode: with the console's own select-with-the-mouse on, a click stops the program's output (not wanted while a shell runs).
pub const ENABLE_QUICK_EDIT_MODE: u32 = 0x0040;
/// Input mode: needed for the quick-edit flag to be taken off.
pub const ENABLE_EXTENDED_FLAGS: u32 = 0x0080;
/// Input mode: keys arrive as the terminal sequences a Unix terminal sends (arrows as `ESC [ A`).
pub const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;

/// Output mode: control characters such as `\n` and `\r` act.
pub const ENABLE_PROCESSED_OUTPUT: u32 = 0x0001;
/// Output mode: the cursor wraps at the end of the line.
pub const ENABLE_WRAP_AT_EOL_OUTPUT: u32 = 0x0002;
/// Output mode: terminal sequences (colours, cursor moves) are shown, not printed.
pub const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
/// Output mode: a line feed does not also return the cursor (not wanted: the shell on the other side sends `\r\n`).
pub const DISABLE_NEWLINE_AUTO_RETURN: u32 = 0x0008;

/// The input mode for a shell: no line collecting, no echo, no Ctrl-C handling, the keys as terminal sequences. Whatever else the console
/// had stays as it was, except the flags that would eat or change keys.
pub fn raw_input(saved: u32) -> u32 {
    (saved
        & !(ENABLE_PROCESSED_INPUT
            | ENABLE_LINE_INPUT
            | ENABLE_ECHO_INPUT
            | ENABLE_WINDOW_INPUT
            | ENABLE_MOUSE_INPUT
            | ENABLE_QUICK_EDIT_MODE))
        | ENABLE_EXTENDED_FLAGS
        | ENABLE_VIRTUAL_TERMINAL_INPUT
}

/// The output mode for a shell: terminal sequences shown, line feeds still start a new line.
pub fn raw_output(saved: u32) -> u32 {
    (saved
        | ENABLE_PROCESSED_OUTPUT
        | ENABLE_WRAP_AT_EOL_OUTPUT
        | ENABLE_VIRTUAL_TERMINAL_PROCESSING)
        & !DISABLE_NEWLINE_AUTO_RETURN
}

/// The input mode for prompts that read one key at a time: the same as a shell's (Ctrl-C arrives as 0x03 so the prompt can put the terminal back).
pub fn keys_input(saved: u32) -> u32 {
    raw_input(saved)
}

/// The output mode for prompts: terminal sequences shown, nothing else changed.
pub fn keys_output(saved: u32) -> u32 {
    saved | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A console as it starts: line input with echo, Ctrl-C handled, quick edit on, normal output.
    const COOKED_IN: u32 = ENABLE_PROCESSED_INPUT
        | ENABLE_LINE_INPUT
        | ENABLE_ECHO_INPUT
        | ENABLE_MOUSE_INPUT
        | ENABLE_QUICK_EDIT_MODE
        | ENABLE_EXTENDED_FLAGS;
    const COOKED_OUT: u32 = ENABLE_PROCESSED_OUTPUT | ENABLE_WRAP_AT_EOL_OUTPUT;

    #[test]
    fn raw_input_takes_off_line_echo_and_ctrl_c_and_asks_for_terminal_sequences() {
        let raw = raw_input(COOKED_IN);
        for off in [
            ENABLE_PROCESSED_INPUT,
            ENABLE_LINE_INPUT,
            ENABLE_ECHO_INPUT,
            ENABLE_WINDOW_INPUT,
            ENABLE_MOUSE_INPUT,
            ENABLE_QUICK_EDIT_MODE,
        ] {
            assert_eq!(raw & off, 0, "flag {off:#x} must be off");
        }
        assert_eq!(
            raw & ENABLE_VIRTUAL_TERMINAL_INPUT,
            ENABLE_VIRTUAL_TERMINAL_INPUT
        );
        assert_eq!(raw & ENABLE_EXTENDED_FLAGS, ENABLE_EXTENDED_FLAGS);
    }

    #[test]
    fn raw_output_shows_terminal_sequences_and_keeps_line_feeds_returning_the_cursor() {
        let raw = raw_output(COOKED_OUT | DISABLE_NEWLINE_AUTO_RETURN);
        assert_eq!(
            raw,
            ENABLE_PROCESSED_OUTPUT
                | ENABLE_WRAP_AT_EOL_OUTPUT
                | ENABLE_VIRTUAL_TERMINAL_PROCESSING
        );
    }

    #[test]
    fn flags_the_console_had_and_we_do_not_touch_are_kept() {
        let odd = 0x1000_0000;
        assert_eq!(raw_input(COOKED_IN | odd) & odd, odd);
        assert_eq!(raw_output(COOKED_OUT | odd) & odd, odd);
    }

    #[test]
    fn the_mode_functions_never_change_what_they_were_given_when_applied_twice() {
        assert_eq!(raw_input(raw_input(COOKED_IN)), raw_input(COOKED_IN));
        assert_eq!(raw_output(raw_output(COOKED_OUT)), raw_output(COOKED_OUT));
        assert_eq!(
            keys_output(keys_output(COOKED_OUT)),
            keys_output(COOKED_OUT)
        );
    }

    #[test]
    fn prompts_read_keys_the_way_a_shell_does_but_leave_output_processing_alone() {
        assert_eq!(keys_input(COOKED_IN), raw_input(COOKED_IN));
        assert_eq!(
            keys_output(COOKED_OUT) & ENABLE_VIRTUAL_TERMINAL_PROCESSING,
            ENABLE_VIRTUAL_TERMINAL_PROCESSING
        );
        assert_eq!(keys_output(COOKED_OUT) & DISABLE_NEWLINE_AUTO_RETURN, 0);
    }
}
