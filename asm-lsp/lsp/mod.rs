//! Core LSP utilities (URI handling, document word lookup, Tree-sitter helpers,
//! and basic protocol responses) plus re-exports for the specialized LSP submodules.

pub mod compile_db;
pub mod completion;
pub mod config;
pub mod diagnostics;
pub mod hover;
pub mod labels;
pub mod navigation;

pub use compile_db::*;
pub use completion::*;
pub use config::*;
pub use diagnostics::*;
pub use hover::*;
pub use labels::*;
pub use navigation::*;

use std::{
    fs::File,
    io::BufRead,
    path::PathBuf,
    str::FromStr as _,
};

use anyhow::{Result, anyhow};
use log::{log, log_enabled, warn};
use lsp_server::{Connection, Message, RequestId, Response};
use lsp_textdocument::FullTextDocument;
use lsp_types::{
    MessageType, Position, Range, TextDocumentContentChangeEvent, TextDocumentPositionParams, Uri,
    notification::Notification as _,
};
use tree_sitter::InputEdit;

use crate::types::Column;

/// Sends an empty, non-error (`null`) response indicating no information was available to
/// the lsp client via `connection`
///
/// # Errors
///
/// Returns `Err` if the response fails to send via `connection`
pub fn send_empty_resp(connection: &Connection, id: RequestId) -> Result<()> {
    let empty_resp = Response {
        id,
        result: Some(serde_json::Value::Null),
        error: None,
    };

    Ok(connection.sender.send(Message::Response(empty_resp))?)
}

/// Sends a notification with to the client
/// Param `message` is the owned type `String` to help reduce redundant allocations
///
/// # Errors
///
/// Returns `Err` if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of the notification fails
pub fn send_notification(message: String, typ: MessageType, connection: &Connection) -> Result<()> {
    let msg_params = lsp_types::ShowMessageParams { typ, message };
    let result = serde_json::to_value(msg_params).unwrap();
    let err_notif = lsp_server::Notification {
        method: lsp_types::notification::ShowMessage::METHOD.to_string(),
        params: result,
    };
    Ok(connection.sender.send(Message::Notification(err_notif))?)
}

/// Convert a UTF-16 column offset on `line` into a valid UTF-8 byte index,
/// clamped to `line.len()`.
#[must_use]
pub fn utf16_col_to_byte(line: &str, col: usize) -> usize {
    let mut utf16 = 0;
    for (byte_idx, ch) in line.char_indices() {
        if utf16 >= col {
            return byte_idx;
        }
        utf16 += ch.len_utf16();
    }
    line.len()
}

/// Convert a UTF-8 byte offset on `line` into a UTF-16 column offset.
#[must_use]
pub fn byte_to_utf16_col(line: &str, byte_idx: usize) -> u32 {
    line[..byte_idx.min(line.len())]
        .chars()
        .map(char::len_utf16)
        .sum::<usize>() as u32
}

/// Find the ([start], [end]) byte indices and the cursor's byte offset in a word
/// on the given line
///
/// Borrowed from RLS
/// characters besides the default alphanumeric and '_'
#[must_use]
pub fn find_word_at_pos(line: &str, col: Column) -> ((Column, Column), usize) {
    let is_ident_char = |c: char| c.is_alphanumeric() || c == '_' || c == '.';

    let cursor_byte = utf16_col_to_byte(line, col);

    let start = line[..cursor_byte]
        .char_indices()
        .rfind(|&(_, c)| !is_ident_char(c))
        .map_or(0, |(i, c)| i + c.len_utf8());

    let end = line[cursor_byte..]
        .char_indices()
        .find(|&(_, c)| !is_ident_char(c))
        .map_or(line.len(), |(i, _)| cursor_byte + i);

    ((start, end), cursor_byte - start)
}

pub enum UriConversion {
    Canonicalized(PathBuf),
    Unchecked(PathBuf),
}

/// Sanitizes the URI path sent by an LSP client
///
/// - "%3A" is replaced by ':' on windows, as this is likely escaped
///   by the emacs client on windows/mingw/msys2
/// - Returning `UriConversion::Canonicalized` indicates a path was able to be
///   canonicalized. This indicates the path is valid and said file exists on disk
/// - Returning `UriConversion::Unchecked` indicates that the path couldn't be
///   canonicalized
///
/// # Panics
///
/// Will panic if `uri` cannot be interpreted as valid utf-8 after being percent-decoded
#[must_use]
pub fn process_uri(uri: &Uri) -> UriConversion {
    let mut clean_path: String =
        url_escape::percent_encoding::percent_decode_str(uri.path().as_str())
            .decode_utf8()
            .unwrap_or_else(|e| {
                panic!(
                    "Invalid encoding for uri \"{}\" -- {e}",
                    uri.path().as_str()
                )
            })
            .to_string();

    // HACK: On Windows, sometimes a leading '/',  e.g. /C:/Users/foo/bar/...
    // is passed as part of the path -- Stuff like Git bash and MSYS2 will accept
    // /C/Users/foo/bar/..., but *not* if the colon is present. Vanila windows
    // will not accept a leading slash at all, but requires the colon after the
    // drive letter, like C:/Users/foo/... So we do our best to clean up here
    if cfg!(windows) && clean_path.contains(':') {
        clean_path = clean_path.strip_prefix('/').unwrap_or(&clean_path).into();
    }

    let Ok(path) = PathBuf::from_str(&clean_path);
    path.canonicalize()
        .map_or(UriConversion::Unchecked(path), |canonicalized| {
            // HACK: On Windows, when a path is canonicalized, sometimes it gets prefixed
            // with "\\?\" -- https://stackoverflow.com/questions/41233684/why-does-my-canonicalized-path-get-prefixed-with
            // That's great and all, but it looks like common tools (like gcc) don't handle
            // this correctly, and you get something like the following:
            // Error: can't open //test.s for reading: No such file or directory
            // The solution? Just cut out the prefix and hope that doesn't break anything else
            if cfg!(windows) {
                #[allow(clippy::option_if_let_else)]
                if let Some(tmp) = canonicalized.to_str().unwrap().strip_prefix("\\\\?\\") {
                    warn!("Stripping Windows canonicalization prefix \"\\\\?\\\" from path");
                    UriConversion::Canonicalized(tmp.into())
                } else {
                    UriConversion::Canonicalized(canonicalized)
                }
            } else {
                UriConversion::Canonicalized(canonicalized)
            }
        })
}

/// Returns the word undernearth the cursor given the specified `TextDocumentPositionParams`
///
/// # Errors
///
/// Will return `Err` if the file cannot be opened
///
/// # Panics
///
/// Will panic if the position parameters specify a line past the end of the file's
/// contents
pub fn get_word_from_file_params(pos_params: &TextDocumentPositionParams) -> Result<String> {
    let uri = &pos_params.text_document.uri;
    let line = pos_params.position.line as usize;
    let col = pos_params.position.character as usize;

    let filepath = PathBuf::from(uri.as_str());
    match filepath.canonicalize() {
        Ok(file) => {
            let file = match File::open(file) {
                Ok(opened) => opened,
                Err(e) => return Err(anyhow!("Couldn't open file -> {:?} -- Error: {e}", uri)),
            };
            let buf_reader = std::io::BufReader::new(file);

            let line_conts = buf_reader.lines().nth(line).unwrap().unwrap();
            let ((start, end), _) = find_word_at_pos(&line_conts, col);
            Ok(String::from(&line_conts[start..end]))
        }
        Err(e) => Err(anyhow!("Filepath get error -- Error: {e}")),
    }
}

/// Returns a string slice to the word in doc specified by the position params,
/// and the cursor's offset into the word
#[must_use]
pub fn get_word_from_pos_params<'a>(
    doc: &'a FullTextDocument,
    pos_params: &TextDocumentPositionParams,
) -> (&'a str, usize) {
    let line_contents = doc.get_content(Some(Range {
        start: Position {
            line: pos_params.position.line,
            character: 0,
        },
        end: Position {
            line: pos_params.position.line,
            character: u32::MAX,
        },
    }));

    let ((word_start, word_end), cursor_offset) =
        find_word_at_pos(line_contents, pos_params.position.character as usize);
    (&line_contents[word_start..word_end], cursor_offset)
}

/// Function allowing us to connect tree sitter's logging with the log crate
#[allow(clippy::needless_pass_by_value)]
pub fn tree_sitter_logger(log_type: tree_sitter::LogType, message: &str) {
    // map tree-sitter log types to log levels, for now set everything to Trace
    let log_level = match log_type {
        tree_sitter::LogType::Parse | tree_sitter::LogType::Lex => log::Level::Trace,
    };

    // tree-sitter logs are incredibly verbose, only forward them to the logger
    // if we *really* need to see what's going on
    if log_enabled!(log_level) {
        log!(log_level, "{}", message);
    }
}

/// Convert an `lsp_types::TextDocumentContentChangeEvent` to a `tree_sitter::InputEdit`.
///
/// `doc` MUST be the document state **before** `change` is applied.
///
/// # Errors
///
/// Returns `Err` if `change.range` is `None`.
pub fn text_doc_change_to_ts_edit(
    change: &TextDocumentContentChangeEvent,
    doc: &FullTextDocument,
) -> Result<InputEdit> {
    let range = change.range.ok_or_else(|| anyhow!("Invalid edit range"))?;
    let start = range.start;
    let end = range.end;

    let start_byte = doc.offset_at(start) as usize;
    let old_end_byte = doc.offset_at(end) as usize;
    let new_end_byte = start_byte + change.text.len();

    let start_line_byte = doc.offset_at(Position {
        line: start.line,
        character: 0,
    }) as usize;
    let old_end_line_byte = doc.offset_at(Position {
        line: end.line,
        character: 0,
    }) as usize;

    let start_col_bytes = start_byte.saturating_sub(start_line_byte);
    let old_end_col_bytes = old_end_byte.saturating_sub(old_end_line_byte);

    let new_end_position = change.text.rfind('\n').map_or_else(
        || tree_sitter::Point {
            row: start.line as usize,
            column: start_col_bytes + change.text.len(),
        },
        |last_nl| {
            let added_lines = change.text.bytes().filter(|&b| b == b'\n').count();
            tree_sitter::Point {
                row: start.line as usize + added_lines,
                column: change.text.len() - last_nl - 1,
            }
        },
    );

    Ok(tree_sitter::InputEdit {
        start_byte,
        old_end_byte,
        new_end_byte,
        start_position: tree_sitter::Point {
            row: start.line as usize,
            column: start_col_bytes,
        },
        old_end_position: tree_sitter::Point {
            row: end.line as usize,
            column: old_end_col_bytes,
        },
        new_end_position,
    })
}
