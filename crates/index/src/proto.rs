//! What the app and the service say over the pipe. A request is one JSON line; the answer is a
//! JSON line ([`Header`]) and then one line per file: `d` or `f`, size, date (seconds since
//! 1970), path, separated by tabs. Windows names can't hold tabs or line breaks.

use std::io::{BufRead, Write};

use openexplorer_i18n::{t, tr};
use serde::{Deserialize, Serialize};

use crate::tree::Row;

/// The service's name, as Windows knows it.
pub const SERVICE: &str = "OpenExplorerIndex";
/// Where the service listens.
pub const PIPE: &str = r"\\.\pipe\OpenExplorerIndex";
/// The longest request read, in bytes.
pub const MAX_REQUEST: usize = 64 << 10;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub text: String,
    /// A folder to search under ("C:\Users\Ana"); everywhere when `None`.
    pub within: Option<String>,
    /// The most rows to send.
    pub limit: usize,
    /// Leaves out hidden files and dotfiles, and whatever is inside hidden folders below
    /// `within`. Absent (an older app): everything, as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip_hidden: bool,
    /// The app's language ("pt-BR", "en"), which the service, a process of its own, doesn't
    /// otherwise know. Absent (an older app): [`Request::english`] says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// English rather than Portuguese, for a service older than [`Request::language`], which
    /// knows only those two. Absent: Portuguese.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub english: bool,
}

impl Request {
    /// The request in the app's current language.
    pub fn in_app_language(mut self) -> Request {
        let id = openexplorer_i18n::locale().id();
        self.language = Some(id.to_string());
        self.english = !id.starts_with("pt");
        self
    }

    /// The language to answer in: the request's, else (an older app, or a language this service
    /// lacks) English or Portuguese as [`Request::english`] says.
    pub fn answer_language(&self) -> &str {
        match self.language.as_deref() {
            Some(id) if openexplorer_i18n::locales().iter().any(|l| l.id() == id) => id,
            _ if self.english => openexplorer_i18n::ENGLISH,
            _ => openexplorer_i18n::PORTUGUESE,
        }
    }

    /// Speaks the request's language from now on.
    pub fn speak(&self) {
        openexplorer_i18n::set_locale(self.answer_language());
    }
}

/// One volume's state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Volume {
    /// "C:\".
    pub root: String,
    pub files: usize,
    /// Still being read: its results are partial or missing.
    pub indexing: bool,
    /// Why it isn't indexed, when it couldn't be.
    pub error: Option<String>,
    /// How long reading it took, in milliseconds, once done.
    pub took_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Header {
    /// Matches in all, of which [`Header::rows`] follow.
    pub total: usize,
    pub rows: usize,
    pub volumes: Vec<Volume>,
    /// When the request itself failed.
    pub error: Option<String>,
    /// How long the search took in the service, in microseconds.
    pub took_us: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    pub header: Header,
    pub rows: Vec<Row>,
}

pub fn write_request(w: &mut impl Write, r: &Request) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(r)?;
    line.push(b'\n');
    w.write_all(&line)?;
    w.flush()
}

/// Reads a request, refusing one longer than [`MAX_REQUEST`].
pub fn read_request(r: &mut impl BufRead) -> Result<Request, String> {
    let mut line = Vec::new();
    std::io::Read::take(&mut *r, MAX_REQUEST as u64 + 1).read_until(b'\n', &mut line).map_err(|e| e.to_string())?;
    if line.len() > MAX_REQUEST {
        return Err(t!("index.request_too_large").into());
    }
    serde_json::from_slice(&line).map_err(|e| tr!("index.invalid_request_error", error = e))
}

pub fn write_answer(w: &mut impl Write, a: &Answer) -> std::io::Result<()> {
    serde_json::to_writer(&mut *w, &a.header)?;
    w.write_all(b"\n")?;
    for r in &a.rows {
        writeln!(w, "{}\t{}\t{}\t{}", if r.is_dir { 'd' } else { 'f' }, r.size, r.modified, r.path)?;
    }
    w.flush()
}

pub fn read_answer(r: &mut impl BufRead) -> Result<Answer, String> {
    let bad = |e: &dyn std::fmt::Display| tr!("index.invalid_answer_from_the_service", error = e);
    let mut line = String::new();
    r.read_line(&mut line).map_err(|e| bad(&e))?;
    let header: Header = serde_json::from_str(&line).map_err(|e| bad(&e))?;
    let mut rows = Vec::with_capacity(header.rows);
    for _ in 0..header.rows {
        line.clear();
        if r.read_line(&mut line).map_err(|e| bad(&e))? == 0 {
            return Err(bad(&t!("index.it_ended_too_soon")));
        }
        let mut f = line.trim_end_matches(['\r', '\n']).splitn(4, '\t');
        let (Some(kind), Some(size), Some(modified), Some(path)) = (f.next(), f.next(), f.next(), f.next()) else { return Err(bad(&line)) };
        rows.push(Row { path: path.to_string(), is_dir: kind == "d", size: size.parse().map_err(|e| bad(&e))?, modified: modified.parse().map_err(|e| bad(&e))? });
    }
    Ok(Answer { header, rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_answers_round_trip() {
        let req = Request { text: "relatório 2025".into(), within: Some("C:\\Users\\Ana Maria".into()), limit: 100, skip_hidden: true, language: Some("de".into()), english: true };
        let mut buf = Vec::new();
        write_request(&mut buf, &req).unwrap();
        assert_eq!(read_request(&mut buf.as_slice()).unwrap(), req);
        let answer = Answer {
            header: Header { total: 9, rows: 2, volumes: vec![Volume { root: "C:\\".into(), files: 3, indexing: false, error: None, took_ms: Some(5) }], error: None, took_us: 40 },
            rows: vec![Row { path: "C:\\Users\\Ana Maria\\Relatório 2025.pdf".into(), is_dir: false, size: 1234, modified: 99 }, Row { path: "C:\\x y".into(), is_dir: true, size: 0, modified: 0 }],
        };
        let mut buf = Vec::new();
        write_answer(&mut buf, &answer).unwrap();
        assert_eq!(read_answer(&mut buf.as_slice()).unwrap(), answer);
        // Cut short, or too long, is an error rather than a hang or a huge read.
        assert!(read_answer(&mut &buf[..buf.len() - 10]).is_err());
        let huge = vec![b'x'; MAX_REQUEST + 10];
        assert!(read_request(&mut huge.as_slice()).is_err());
    }

    /// An older app sends only `english`; a language the service lacks falls back to it too.
    #[test]
    fn requests_speak_their_language() {
        let older: Request = serde_json::from_str(r#"{"text":"a","within":null,"limit":1,"english":true}"#).unwrap();
        assert_eq!((older.language.as_deref(), older.english, older.answer_language()), (None, true, "en"));
        let unknown = Request { language: Some("xx".into()), ..Request::default() };
        let english = Request { language: Some("en".into()), ..Request::default() };
        assert_eq!((unknown.answer_language(), english.answer_language()), ("pt-BR", "en"));
    }
}
