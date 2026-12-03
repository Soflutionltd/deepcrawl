//! Office documents, read as text: Word (.docx), Excel (.xlsx) and PowerPoint (.pptx).
//!
//! Like a PDF, a document is read by a short-lived copy of this executable: see
//! [`crate::reader`]. The server itself only looks at the bytes of the file to tell
//! which kind it is.

use std::collections::HashMap;
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use calamine::{Data, Reader as _, Xlsx};
use memchr::memmem;
use quick_xml::Reader;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::reader::{self, Refusal};

/// First argument that makes this executable read one office document from its input.
pub const READER_ARGUMENT: &str = "--office-text";
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// A larger file is refused before it is handed to the reader.
pub const MAX_OFFICE_BYTES: usize = 50 * 1024 * 1024;
/// The answer of the reader is not read past this: the text of the document, as JSON.
const MAX_ANSWER_BYTES: u64 = 64 * 1024 * 1024;
/// What the parts of a document may weigh together once unpacked, as the file declares it.
const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;
/// One part is not unpacked past this, whatever the file declares.
const MAX_PART_BYTES: u64 = 128 * 1024 * 1024;
/// How every zip archive starts, and an office document is one.
const ZIP_SIGNATURE: &[u8] = b"PK\x03\x04";
/// How a file in the format Office wrote before 2007 starts (.doc, .xls, .ppt), which is
/// also the envelope of a document protected by a password.
const OLDER_SIGNATURE: &[u8] = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1";
/// Where the name of the first file of a zip archive starts, and where its length is.
const FIRST_NAME: usize = 30;
const FIRST_NAME_LENGTH: usize = 26;
/// What the first file of an office document is called, or the folder it is in.
const FIRST_NAMES: [&[u8]; 7] = [
    b"[Content_Types].xml",
    b"_rels/",
    b"docProps/",
    b"customXml/",
    b"word/",
    b"xl/",
    b"ppt/",
];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum OfficeError {
    #[error("the document is {megabytes} MB, more than the {} MB read", MAX_OFFICE_BYTES / 1024 / 1024)]
    TooLarge { megabytes: usize },
    #[error("the document reader is not available ({0})")]
    Unavailable(String),
    #[error("the document could not be read ({0})")]
    Unreadable(String),
    #[error("the document reader gave no answer within {0} s")]
    Timeout(u64),
    #[error("the document has no text")]
    NoText,
    #[error("the text of the document is more than the {} MB read", MAX_ANSWER_BYTES / 1024 / 1024)]
    TooMuchText,
}

/// Which office document a file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Sheets,
    Slides,
}

impl Kind {
    /// The part every document of this kind has.
    fn main_part(self) -> &'static str {
        match self {
            Self::Word => "word/document.xml",
            Self::Sheets => "xl/workbook.xml",
            Self::Slides => "ppt/presentation.xml",
        }
    }
}

/// True when a file that starts with these bytes may be an office document, which is
/// then allowed the size of a document. An archive of anything else keeps the limit of
/// a page.
pub fn may_be_office(start: &[u8]) -> bool {
    if !start.starts_with(ZIP_SIGNATURE) {
        return false;
    }
    let Some(length) = start.get(FIRST_NAME_LENGTH..FIRST_NAME_LENGTH + 2) else {
        return false;
    };
    let length = usize::from(u16::from_le_bytes([length[0], length[1]]));
    let name = &start[FIRST_NAME.min(start.len())..(FIRST_NAME + length).min(start.len())];
    FIRST_NAMES.iter().any(|known| name.starts_with(known))
}

/// True when these bytes are an office document, whatever the server called them: one
/// this program reads, or one it can only say why it does not read. The names of the
/// files of a zip archive are written in it as they are: the archive is not opened
/// here, and which kind of document it is is left to the reader.
pub fn looks_like_office(bytes: &[u8]) -> bool {
    if bytes.starts_with(OLDER_SIGNATURE) {
        return true;
    }
    bytes.starts_with(ZIP_SIGNATURE)
        && [Kind::Word, Kind::Sheets, Kind::Slides]
            .into_iter()
            .any(|kind| memmem::find(bytes, kind.main_part().as_bytes()).is_some())
}

/// What the reader writes out.
#[derive(Debug, Serialize, Deserialize)]
struct Text {
    markdown: String,
}

/// Reads one office document from standard input and writes its text to standard output.
pub fn run_reader() -> ExitCode {
    let mut bytes = Vec::new();
    if let Err(error) = std::io::stdin().lock().read_to_end(&mut bytes) {
        eprintln!("the file could not be received: {error}");
        return ExitCode::FAILURE;
    }
    let markdown = match to_markdown(&bytes) {
        Ok(markdown) => markdown,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let written = serde_json::to_vec(&Text { markdown })
        .map_err(|error| error.to_string())
        .and_then(|answer| {
            std::io::stdout()
                .lock()
                .write_all(&answer)
                .map_err(|error| error.to_string())
        });
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("the text could not be handed back: {error}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug, Clone)]
pub struct OfficeReader {
    executable: PathBuf,
}

impl OfficeReader {
    /// The reader inside this very executable. `None` when the program cannot tell where it is.
    pub fn embedded() -> Option<Self> {
        // A test binary has no reader mode: started with the argument, it would run its tests.
        if cfg!(test) {
            return None;
        }
        let executable = std::env::current_exe().ok()?;
        Some(Self { executable })
    }

    /// The text of the document as markdown.
    pub async fn read(&self, bytes: &[u8]) -> Result<String, OfficeError> {
        if bytes.len() > MAX_OFFICE_BYTES {
            return Err(OfficeError::TooLarge {
                megabytes: bytes.len() / 1024 / 1024,
            });
        }
        let asking = reader::ask(&self.executable, READER_ARGUMENT, bytes, MAX_ANSWER_BYTES);
        let answer = tokio::time::timeout(READ_TIMEOUT, asking)
            .await
            .map_err(|_| OfficeError::Timeout(READ_TIMEOUT.as_secs()))?
            .map_err(|refusal| match refusal {
                Refusal::Unavailable(reason) => OfficeError::Unavailable(reason),
                Refusal::Stopped(reason) => OfficeError::Unreadable(reason),
                Refusal::TooMuch => OfficeError::TooMuchText,
            })?;
        let text: Text = serde_json::from_slice(&answer)
            .map_err(|error| OfficeError::Unreadable(error.to_string()))?;
        if text.markdown.is_empty() {
            return Err(OfficeError::NoText);
        }
        Ok(text.markdown)
    }
}

type Archive<'a> = ZipArchive<Cursor<&'a [u8]>>;

/// The text of an office document as markdown; empty when it has none.
fn to_markdown(bytes: &[u8]) -> Result<String, String> {
    if bytes.starts_with(OLDER_SIGNATURE) {
        return Err(
            "it is protected by a password, or in the older .doc, .xls or .ppt format, which is not read"
                .to_owned(),
        );
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("not a Word, Excel or PowerPoint document: {error}"))?;
    // By the parts the archive lists, not by its bytes: a presentation may carry a
    // Word document inside it.
    let kind = [Kind::Word, Kind::Sheets, Kind::Slides]
        .into_iter()
        .find(|kind| archive.index_for_name(kind.main_part()).is_some())
        .ok_or("not a Word, Excel or PowerPoint document")?;
    // A few kilobytes can declare gigabytes: refused before anything is unpacked.
    let mut declared: u64 = 0;
    for index in 0..archive.len() {
        let part = archive
            .by_index(index)
            .map_err(|error| format!("a part cannot be read: {error}"))?;
        declared = declared.saturating_add(part.size());
    }
    if declared > MAX_UNPACKED_BYTES {
        return Err(format!(
            "its parts weigh {} MB once unpacked, more than the {} MB read",
            declared / 1024 / 1024,
            MAX_UNPACKED_BYTES / 1024 / 1024
        ));
    }
    match kind {
        Kind::Word => word(&mut archive),
        Kind::Slides => slides(&mut archive),
        Kind::Sheets => sheets(bytes),
    }
}

/// One part of the document as text, or `None` when the document has no such part.
fn part(archive: &mut Archive<'_>, name: &str) -> Result<Option<String>, String> {
    let file = match archive.by_name(name) {
        Ok(file) => file,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(format!("{name}: {error}")),
    };
    let mut text = String::new();
    file.take(MAX_PART_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("{name}: {error}"))?;
    if text.len() as u64 > MAX_PART_BYTES {
        return Err(format!(
            "{name} is more than the {} MB read",
            MAX_PART_BYTES / 1024 / 1024
        ));
    }
    Ok(Some(text))
}

fn required(archive: &mut Archive<'_>, name: &str) -> Result<String, String> {
    part(archive, name)?.ok_or_else(|| format!("{name} is missing"))
}

/// The value of an attribute, as it is written.
fn attribute(element: &BytesStart<'_>, name: &str) -> Option<String> {
    let found = element.try_get_attribute(name).ok()??;
    Some(String::from_utf8_lossy(&found.value).into_owned())
}

/// Adds to `text` what a text event holds: plain text, CDATA and entity references
/// arrive as separate events.
fn push_text(event: &Event<'_>, text: &mut String) -> Result<(), String> {
    let failed = |error: &dyn std::fmt::Display| error.to_string();
    match event {
        Event::Text(plain) => text.push_str(&plain.decode().map_err(|error| failed(&error))?),
        Event::CData(data) => text.push_str(&data.decode().map_err(|error| failed(&error))?),
        Event::GeneralRef(reference) => {
            match reference
                .resolve_char_ref()
                .map_err(|error| failed(&error))?
            {
                Some(character) => text.push(character),
                None => {
                    let name = reference.decode().map_err(|error| failed(&error))?;
                    let resolved = resolve_predefined_entity(&name)
                        .ok_or_else(|| format!("unknown entity &{name};"))?;
                    text.push_str(resolved);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Calls `visit` with every event of an XML part outside the `mc:Fallback` elements,
/// which repeat for older programs what the document already says.
fn walk(xml: &str, mut visit: impl FnMut(&Event<'_>) -> Result<(), String>) -> Result<(), String> {
    let mut reader = Reader::from_str(xml);
    let mut fallbacks = 0usize;
    loop {
        let event = reader.read_event().map_err(|error| error.to_string())?;
        match &event {
            Event::Eof => return Ok(()),
            Event::Start(element) if element.name().as_ref() == b"mc:Fallback" => fallbacks += 1,
            Event::End(element) if element.name().as_ref() == b"mc:Fallback" => {
                fallbacks = fallbacks.saturating_sub(1);
            }
            _ if fallbacks == 0 => visit(&event)?,
            _ => {}
        }
    }
}

/// A table as markdown, its first row as the header. Empty rows are left out.
fn table(rows: &[Vec<String>]) -> String {
    let cell = |text: &String| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace('|', "\\|")
    };
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(cell).collect::<Vec<_>>())
        .filter(|row| row.iter().any(|cell| !cell.is_empty()))
        .collect();
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    if width == 0 {
        return String::new();
    }
    let line = |row: &[String]| {
        let mut cells: Vec<&str> = row.iter().map(String::as_str).collect();
        cells.resize(width, "");
        format!("| {} |", cells.join(" | "))
    };
    let mut lines = vec![line(&rows[0]), format!("|{}", " --- |".repeat(width))];
    lines.extend(rows[1..].iter().map(|row| line(row)));
    lines.join("\n")
}

/// A table being read: cells of the row being read, rows read so far.
#[derive(Default)]
struct Table {
    rows: Vec<Vec<String>>,
    row: Vec<String>,
    cell: String,
}

impl Table {
    /// A paragraph of the cell being read.
    fn add(&mut self, text: &str) {
        if !self.cell.is_empty() && !text.is_empty() {
            self.cell.push(' ');
        }
        self.cell.push_str(text);
    }

    fn end_cell(&mut self) {
        self.row.push(std::mem::take(&mut self.cell));
    }

    fn end_row(&mut self) {
        self.rows.push(std::mem::take(&mut self.row));
    }
}

/// The heading level of each paragraph style of a Word document, by the identifier
/// paragraphs name it with. The identifier changes with the language of Word; the name
/// of a built-in style does not.
fn heading_styles(styles: &str) -> Result<HashMap<String, usize>, String> {
    let mut levels = HashMap::new();
    let mut style: Option<String> = None;
    walk(styles, |event| {
        match event {
            Event::Start(element) if element.name().as_ref() == b"w:style" => {
                style = attribute(element, "w:styleId");
            }
            Event::End(element) if element.name().as_ref() == b"w:style" => style = None,
            Event::Start(element) | Event::Empty(element)
                if element.name().as_ref() == b"w:name" =>
            {
                let name = attribute(element, "w:val")
                    .unwrap_or_default()
                    .to_lowercase();
                let level = match name.as_str() {
                    "title" => Some(1),
                    other => other
                        .strip_prefix("heading ")
                        .and_then(|level| level.parse::<usize>().ok())
                        .filter(|level| (1..=6).contains(level)),
                };
                if let (Some(style), Some(level)) = (&style, level) {
                    levels.insert(style.clone(), level);
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(levels)
}

/// A paragraph of a Word document being read.
#[derive(Default)]
struct Paragraph {
    text: String,
    heading: Option<usize>,
    listed: bool,
}

/// A Word document: headings, paragraphs, list items and tables, in their order.
fn word(archive: &mut Archive<'_>) -> Result<String, String> {
    let headings = match part(archive, "word/styles.xml")? {
        Some(styles) => heading_styles(&styles)?,
        // Styles are optional: without them no paragraph is a heading.
        None => HashMap::new(),
    };
    let document = required(archive, Kind::Word.main_part())?;
    // Each block with whether it is a list item, which is not set apart from the next one.
    let mut blocks: Vec<(String, bool)> = Vec::new();
    // A text box is a paragraph inside a paragraph, a table may hold a table.
    let mut paragraphs: Vec<Paragraph> = Vec::new();
    let mut tables: Vec<Table> = Vec::new();
    let mut in_text = false;
    walk(&document, |event| {
        match event {
            Event::Start(element) => match element.name().as_ref() {
                b"w:p" => paragraphs.push(Paragraph::default()),
                b"w:t" => in_text = true,
                b"w:tbl" => tables.push(Table::default()),
                _ => {}
            },
            Event::End(element) => match element.name().as_ref() {
                b"w:t" => in_text = false,
                b"w:p" => {
                    if let Some(paragraph) = paragraphs.pop() {
                        let text = paragraph.text.trim();
                        match tables.last_mut() {
                            Some(table) => table.add(text),
                            None if text.is_empty() => {}
                            None => blocks.push(match (paragraph.heading, paragraph.listed) {
                                (Some(level), _) => {
                                    (format!("{} {text}", "#".repeat(level)), false)
                                }
                                (None, true) => (format!("- {text}"), true),
                                (None, false) => (text.to_owned(), false),
                            }),
                        }
                    }
                }
                b"w:tc" => {
                    if let Some(table) = tables.last_mut() {
                        table.end_cell();
                    }
                }
                b"w:tr" => {
                    if let Some(table) = tables.last_mut() {
                        table.end_row();
                    }
                }
                b"w:tbl" => {
                    if let Some(finished) = tables.pop() {
                        let rendered = table(&finished.rows);
                        match tables.last_mut() {
                            // A table inside a cell is read as the text of that cell.
                            Some(outer) => {
                                let text: Vec<String> = finished.rows.concat();
                                outer.add(&text.join(" "));
                            }
                            None if rendered.is_empty() => {}
                            None => blocks.push((rendered, false)),
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
        if let Event::Start(element) | Event::Empty(element) = event
            && let Some(paragraph) = paragraphs.last_mut()
        {
            match element.name().as_ref() {
                b"w:pStyle" => {
                    paragraph.heading =
                        attribute(element, "w:val").and_then(|style| headings.get(&style).copied());
                }
                b"w:numPr" => paragraph.listed = true,
                b"w:tab" => paragraph.text.push(' '),
                b"w:br" | b"w:cr" => paragraph.text.push('\n'),
                _ => {}
            }
        }
        if in_text && let Some(paragraph) = paragraphs.last_mut() {
            push_text(event, &mut paragraph.text)?;
        }
        Ok(())
    })?;
    let mut markdown = String::new();
    let mut after_item = false;
    for (block, listed) in blocks {
        if !markdown.is_empty() {
            markdown.push_str(if listed && after_item { "\n" } else { "\n\n" });
        }
        markdown.push_str(&block);
        after_item = listed;
    }
    Ok(markdown)
}

/// The parts of the slides of a presentation, in the order they are shown.
fn slide_parts(archive: &mut Archive<'_>) -> Result<Vec<String>, String> {
    let mut targets: HashMap<String, String> = HashMap::new();
    let relations = required(archive, "ppt/_rels/presentation.xml.rels")?;
    walk(&relations, |event| {
        if let Event::Start(element) | Event::Empty(element) = event
            && element.name().as_ref() == b"Relationship"
            && let (Some(id), Some(target)) =
                (attribute(element, "Id"), attribute(element, "Target"))
        {
            targets.insert(id, target);
        }
        Ok(())
    })?;
    let presentation = required(archive, Kind::Slides.main_part())?;
    let mut parts = Vec::new();
    walk(&presentation, |event| {
        if let Event::Start(element) | Event::Empty(element) = event
            && element.name().as_ref() == b"p:sldId"
        {
            let id = attribute(element, "r:id").ok_or("a slide has no relation")?;
            let target = targets
                .get(&id)
                .ok_or_else(|| format!("the slide {id} is not in the relations"))?;
            parts.push(match target.strip_prefix('/') {
                Some(absolute) => absolute.to_owned(),
                None => format!("ppt/{target}"),
            });
        }
        Ok(())
    })?;
    Ok(parts)
}

/// A presentation: a section for each slide that says something, with its title.
fn slides(archive: &mut Archive<'_>) -> Result<String, String> {
    let mut sections = Vec::new();
    for (index, name) in slide_parts(archive)?.iter().enumerate() {
        let slide = required(archive, name)?;
        let mut title = String::new();
        let mut blocks: Vec<String> = Vec::new();
        let mut paragraph: Option<String> = None;
        let mut tables: Vec<Table> = Vec::new();
        let mut in_title = false;
        let mut in_text = false;
        walk(&slide, |event| {
            match event {
                Event::Start(element) | Event::Empty(element)
                    if element.name().as_ref() == b"p:ph" =>
                {
                    in_title = matches!(
                        attribute(element, "type").as_deref(),
                        Some("title" | "ctrTitle")
                    );
                }
                Event::Empty(element) if element.name().as_ref() == b"a:br" => {
                    if let Some(paragraph) = paragraph.as_mut() {
                        paragraph.push('\n');
                    }
                }
                Event::Start(element) => match element.name().as_ref() {
                    b"a:p" => paragraph = Some(String::new()),
                    b"a:t" => in_text = true,
                    b"a:tbl" => tables.push(Table::default()),
                    _ => {}
                },
                Event::End(element) => match element.name().as_ref() {
                    b"a:t" => in_text = false,
                    b"p:sp" => in_title = false,
                    b"a:p" => {
                        if let Some(finished) = paragraph.take() {
                            let text = finished.trim();
                            match tables.last_mut() {
                                Some(table) => table.add(text),
                                None if text.is_empty() => {}
                                None if in_title && title.is_empty() => {
                                    title = text.split_whitespace().collect::<Vec<_>>().join(" ");
                                }
                                None => blocks.push(text.to_owned()),
                            }
                        }
                    }
                    b"a:tc" => {
                        if let Some(table) = tables.last_mut() {
                            table.end_cell();
                        }
                    }
                    b"a:tr" => {
                        if let Some(table) = tables.last_mut() {
                            table.end_row();
                        }
                    }
                    b"a:tbl" => {
                        if let Some(finished) = tables.pop() {
                            let rendered = table(&finished.rows);
                            if !rendered.is_empty() {
                                blocks.push(rendered);
                            }
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
            if in_text && let Some(paragraph) = paragraph.as_mut() {
                push_text(event, paragraph)?;
            }
            Ok(())
        })?;
        if title.is_empty() && blocks.is_empty() {
            continue;
        }
        let number = index + 1;
        let heading = if title.is_empty() {
            format!("## Slide {number}")
        } else {
            format!("## Slide {number}: {title}")
        };
        sections.push(
            std::iter::once(heading)
                .chain(blocks)
                .collect::<Vec<_>>()
                .join("\n\n"),
        );
    }
    Ok(sections.join("\n\n"))
}

/// A workbook: a section for each sheet that holds something, as a table.
fn sheets(bytes: &[u8]) -> Result<String, String> {
    let mut workbook: Xlsx<_> = calamine::open_workbook_from_rs(Cursor::new(bytes))
        .map_err(|error: calamine::XlsxError| error.to_string())?;
    let mut sections = Vec::new();
    for name in workbook.sheet_names() {
        let range = workbook
            .worksheet_range(&name)
            .map_err(|error| format!("{name}: {error}"))?;
        let rows: Vec<Vec<String>> = range
            .rows()
            .map(|row| row.iter().map(cell_text).collect())
            .collect();
        let rendered = table(&rows);
        if !rendered.is_empty() {
            sections.push(format!("## {name}\n\n{rendered}"));
        }
    }
    Ok(sections.join("\n\n"))
}

/// What a cell shows: a date as a date, not as the number Excel keeps it as.
fn cell_text(cell: &Data) -> String {
    match cell {
        Data::DateTime(moment) if moment.is_datetime() => match moment.as_datetime() {
            Some(date) => {
                let written = date.format("%Y-%m-%d %H:%M:%S").to_string();
                match written.strip_suffix(" 00:00:00") {
                    Some(day) => day.to_owned(),
                    None => written,
                }
            }
            None => cell.to_string(),
        },
        other => other.to_string(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    /// A zip archive of these parts, in this order.
    pub fn archive(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in parts {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .expect("the part is started");
            writer
                .write_all(content.as_bytes())
                .expect("the part is written");
        }
        writer.finish().expect("the archive is closed").into_inner()
    }

    const WORD_STYLES: &str = r#"<w:styles xmlns:w="w"><w:style w:type="paragraph" w:styleId="Titre1"><w:name w:val="heading 1"/></w:style><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style></w:styles>"#;

    /// A Word document with the body given, in a style sheet written by a French Word.
    pub fn sample_docx(body: &str) -> Vec<u8> {
        archive(&[
            ("[Content_Types].xml", "<Types/>"),
            ("word/styles.xml", WORD_STYLES),
            (
                "word/document.xml",
                &format!(
                    r#"<w:document xmlns:w="w" xmlns:mc="mc"><w:body>{body}</w:body></w:document>"#
                ),
            ),
        ])
    }

    fn paragraph(text: &str) -> String {
        format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>")
    }

    #[test]
    fn a_document_is_recognised_by_what_it_holds_not_by_its_name() {
        assert!(looks_like_office(&sample_docx("")));
        assert!(may_be_office(&sample_docx("")));
        let other = archive(&[("readme.txt", "word/ is a folder name")]);
        assert!(!looks_like_office(&other));
        assert!(!may_be_office(&other));
        assert!(!looks_like_office(b"<html>word/document.xml</html>"));
        assert!(!may_be_office(b"PK\x03\x04"));
        assert!(!may_be_office(b""));
    }

    #[test]
    fn a_document_protected_by_a_password_or_in_the_older_format_is_said_so() {
        let older = [OLDER_SIGNATURE, &[0u8; 64]].concat();
        assert!(looks_like_office(&older));
        let refusal = to_markdown(&older).expect_err("it is not read");
        assert!(refusal.contains("protected by a password"), "{refusal}");
    }

    #[test]
    fn a_presentation_that_carries_a_word_document_is_read_as_a_presentation() {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        // First, and as it is: the bytes of the presentation name a Word part before its own.
        writer
            .start_file("ppt/embeddings/notes.docx", stored)
            .expect("the part is started");
        writer
            .write_all(&sample_docx(&paragraph("carried")))
            .expect("the part is written");
        for (name, content) in [
            (
                "ppt/presentation.xml",
                r#"<p:presentation xmlns:p="p" xmlns:r="r"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#,
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Target="slides/slide1.xml"/></Relationships>"#,
            ),
            (
                "ppt/slides/slide1.xml",
                r#"<p:sld xmlns:p="p" xmlns:a="a"><p:sp><p:txBody><a:p><a:r><a:t>shown</a:t></a:r></a:p></p:txBody></p:sp></p:sld>"#,
            ),
        ] {
            writer
                .start_file(name, SimpleFileOptions::default())
                .expect("the part is started");
            writer
                .write_all(content.as_bytes())
                .expect("the part is written");
        }
        let presentation = writer.finish().expect("the archive is closed").into_inner();
        assert!(looks_like_office(&presentation));
        assert_eq!(
            to_markdown(&presentation).expect("the presentation is read"),
            "## Slide 1\n\nshown"
        );
    }

    #[test]
    fn a_word_document_keeps_its_headings_lists_and_tables() {
        let body = [
            r#"<w:p><w:pPr><w:pStyle w:val="Titre1"/></w:pPr><w:r><w:t>Report</w:t></w:r></w:p>"#.to_owned(),
            r#"<w:p><w:r><w:t xml:space="preserve">Sales &amp; costs, </w:t></w:r><w:r><w:t>year 3</w:t></w:r></w:p>"#.to_owned(),
            r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/></w:numPr></w:pPr><w:r><w:t>first</w:t></w:r></w:p>"#.to_owned(),
            r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/></w:numPr></w:pPr><w:r><w:t>second</w:t></w:r></w:p>"#.to_owned(),
            "<w:p/>".to_owned(),
            format!(
                "<w:tbl><w:tr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr><w:tr><w:tc>{}{}</w:tc><w:tc>{}</w:tc></w:tr></w:tbl>",
                paragraph("Name"),
                paragraph("Count"),
                paragraph("a|b"),
                paragraph("more"),
                paragraph("3"),
            ),
            paragraph("The end"),
        ]
        .concat();
        assert_eq!(
            to_markdown(&sample_docx(&body)).expect("the document is read"),
            "# Report\n\nSales & costs, year 3\n\n- first\n- second\n\n| Name | Count |\n| --- | --- |\n| a\\|b more | 3 |\n\nThe end"
        );
    }

    #[test]
    fn what_is_repeated_for_older_programs_and_what_was_deleted_is_left_out() {
        let body = format!(
            "<w:p><w:r><mc:AlternateContent><mc:Choice>{}</mc:Choice><mc:Fallback>{}</mc:Fallback></mc:AlternateContent></w:r><w:del><w:r><w:delText>gone</w:delText></w:r></w:del><w:r><w:t>kept</w:t></w:r></w:p>",
            paragraph("in a box"),
            paragraph("in a box"),
        );
        assert_eq!(
            to_markdown(&sample_docx(&body)).expect("the document is read"),
            "in a box\n\nkept"
        );
    }

    #[test]
    fn a_document_without_text_reads_as_nothing_and_a_broken_one_is_refused() {
        assert_eq!(to_markdown(&sample_docx("<w:p/>")), Ok(String::new()));
        assert!(to_markdown(&sample_docx("<w:p><w:r><w:t>cut")).is_err());
        assert!(to_markdown(&archive(&[("readme.txt", "hello")])).is_err());
        let mut cut = sample_docx(&paragraph("Hello"));
        cut.truncate(cut.len() / 2);
        assert!(to_markdown(&cut).is_err());
    }

    #[test]
    fn the_slides_of_a_presentation_come_in_the_order_they_are_shown() {
        let slide = |title: &str, body: &str| {
            format!(
                r#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:txBody>{body}</p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
            )
        };
        let presentation = archive(&[
            ("[Content_Types].xml", "<Types/>"),
            (
                "ppt/presentation.xml",
                r#"<p:presentation xmlns:p="p" xmlns:r="r"><p:sldIdLst><p:sldId id="256" r:id="rId3"/><p:sldId id="257" r:id="rId2"/><p:sldId id="258" r:id="rId4"/></p:sldIdLst></p:presentation>"#,
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                r#"<Relationships><Relationship Id="rId2" Target="slides/slide1.xml"/><Relationship Id="rId3" Target="slides/slide2.xml"/><Relationship Id="rId4" Target="/ppt/slides/slide3.xml"/></Relationships>"#,
            ),
            (
                "ppt/slides/slide1.xml",
                &slide(
                    "Second shown",
                    "<a:p><a:r><a:t>one</a:t></a:r><a:r><a:t> line</a:t></a:r></a:p><a:p><a:r><a:t>another</a:t></a:r></a:p>",
                ),
            ),
            ("ppt/slides/slide2.xml", &slide("First shown", "<a:p/>")),
            ("ppt/slides/slide3.xml", r#"<p:sld xmlns:p="p"/>"#),
        ]);
        assert!(looks_like_office(&presentation));
        assert_eq!(
            to_markdown(&presentation).expect("the presentation is read"),
            "## Slide 1: First shown\n\n## Slide 2: Second shown\n\none line\n\nanother"
        );
    }

    #[test]
    fn the_sheets_of_a_workbook_are_tables() {
        let sheet = |rows: &str| {
            format!(
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows}</sheetData></worksheet>"#
            )
        };
        let workbook = archive(&[
            (
                "[Content_Types].xml",
                r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Stock" sheetId="1" r:id="rId1"/><sheet name="Empty" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                &sheet(
                    r#"<row r="1"><c r="A1" t="inlineStr"><is><t>Item</t></is></c><c r="B1" t="inlineStr"><is><t>Count</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>Bolts</t></is></c><c r="B2"><v>3</v></c></row><row r="4"><c r="A4" t="inlineStr"><is><t>Nuts</t></is></c><c r="B4"><v>2.5</v></c></row>"#,
                ),
            ),
            ("xl/worksheets/sheet2.xml", &sheet("")),
        ]);
        assert!(looks_like_office(&workbook));
        assert_eq!(
            to_markdown(&workbook).expect("the workbook is read"),
            "## Stock\n\n| Item | Count |\n| --- | --- |\n| Bolts | 3 |\n| Nuts | 2.5 |"
        );
    }

    #[test]
    fn a_file_too_large_is_refused_before_it_is_read() {
        let reader = OfficeReader {
            executable: PathBuf::from("/nonexistent"),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime builds");
        let refusal = runtime.block_on(reader.read(&vec![0; MAX_OFFICE_BYTES + 1]));
        assert_eq!(refusal, Err(OfficeError::TooLarge { megabytes: 50 }));
    }
}
