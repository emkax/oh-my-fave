use std::io::{Cursor, Read, Write};

use flate2::read::ZlibDecoder;
use harness_core::{HarnessError, Result};
use quick_xml::events::Event;
use quick_xml::{Reader, Writer};
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const MAX_ARCHIVE_ENTRIES: usize = 256;
pub const MAX_UNCOMPRESSED_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSheet {
    pub name: String,
    pub rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSpreadsheet {
    pub sheets: Vec<ParsedSheet>,
}

impl ParsedSpreadsheet {
    pub fn to_plain_text(&self) -> String {
        let mut out = String::new();
        for sheet in &self.sheets {
            out.push_str(&format!("# Sheet: {}\n", sheet.name));
            for row in &sheet.rows {
                out.push_str(&row.join("\t"));
                out.push('\n');
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedDocument {
    pub paragraphs: Vec<String>,
}

impl ParsedDocument {
    pub fn to_plain_text(&self) -> String {
        self.paragraphs.join("\n")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedPdf {
    pub text: String,
}

fn validate_safe_xml_bytes(xml: &str, label: &str) -> Result<()> {
    let upper = xml.to_ascii_uppercase();
    if upper.contains("<!DOCTYPE") || upper.contains("<!ENTITY") {
        return Err(HarnessError::PolicyDenied(format!(
            "XML XXE/DTD construct rejected in {label}"
        )));
    }
    Ok(())
}

fn check_ooxml_safety(archive: &mut ZipArchive<Cursor<&[u8]>>) -> Result<()> {
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(HarnessError::PolicyDenied(format!(
            "archive entry count {} exceeds safe limit {}",
            archive.len(),
            MAX_ARCHIVE_ENTRIES
        )));
    }
    let mut total_uncompressed = 0usize;
    for i in 0..archive.len() {
        let file = archive
            .by_index(i)
            .map_err(|e| HarnessError::Validation(format!("corrupt zip entry: {e}")))?;
        let name_l = file.name().to_ascii_lowercase();
        if name_l.contains("..") || name_l.starts_with('/') || name_l.starts_with('\\') {
            return Err(HarnessError::PolicyDenied(format!(
                "unsafe archive entry path '{}'",
                file.name()
            )));
        }
        if name_l.contains("vbaproject") || name_l.ends_with(".bin") {
            return Err(HarnessError::PolicyDenied(format!(
                "macro/binary part rejected in OOXML archive: '{}'",
                file.name()
            )));
        }
        let sz = usize::try_from(file.size()).unwrap_or(usize::MAX);
        total_uncompressed = total_uncompressed.saturating_add(sz);
        if total_uncompressed > MAX_UNCOMPRESSED_BYTES {
            return Err(HarnessError::PolicyDenied(
                "OOXML uncompressed size exceeds safe 16 MiB zip-bomb cap".into(),
            ));
        }
    }
    Ok(())
}

fn read_zip_text(archive: &mut ZipArchive<Cursor<&[u8]>>, path: &str) -> Result<Option<String>> {
    let Ok(f) = archive.by_name(path) else {
        return Ok(None);
    };
    let mut buf = String::new();
    f.take(MAX_UNCOMPRESSED_BYTES as u64)
        .read_to_string(&mut buf)
        .map_err(|e| HarnessError::Validation(format!("read '{path}': {e}")))?;
    validate_safe_xml_bytes(&buf, path)?;
    Ok(Some(buf))
}

fn parse_shared_strings(xml: &str) -> Result<Vec<String>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut strings = Vec::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut current = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if is_tag(e.name().as_ref(), b"si") {
                    in_si = true;
                    current.clear();
                } else if in_si && is_tag(e.name().as_ref(), b"t") {
                    in_t = true;
                }
            }
            Ok(Event::End(ref e)) => {
                if is_tag(e.name().as_ref(), b"t") {
                    in_t = false;
                } else if is_tag(e.name().as_ref(), b"si") {
                    in_si = false;
                    strings.push(std::mem::take(&mut current));
                }
            }
            Ok(Event::Text(e)) if in_si && in_t => {
                let decoded = e
                    .unescape()
                    .map_err(|err| HarnessError::Validation(format!("xml unescape: {err}")))?;
                current.push_str(&decoded);
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(HarnessError::Validation(format!(
                    "sharedStrings XML parse error: {e}"
                )));
            }
            _ => {}
        }
    }
    Ok(strings)
}

fn is_tag(raw: &[u8], expected: &[u8]) -> bool {
    let local = match raw.iter().rposition(|&b| b == b':') {
        Some(pos) => &raw[pos + 1..],
        None => raw,
    };
    local == expected
}

/// Safely reads an `.xlsx` workbook (read-only), rejecting macros, XXE, and oversized archives.
pub fn parse_xlsx_bytes(bytes: &[u8]) -> Result<ParsedSpreadsheet> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| HarnessError::Validation(format!("invalid XLSX zip: {e}")))?;
    check_ooxml_safety(&mut archive)?;

    if let Some(ct) = read_zip_text(&mut archive, "[Content_Types].xml")?
        && ct.to_ascii_lowercase().contains("macroenabled")
    {
        return Err(HarnessError::PolicyDenied(
            "macro-enabled spreadsheet content type rejected".into(),
        ));
    }

    let shared = match read_zip_text(&mut archive, "xl/sharedStrings.xml")? {
        Some(xml) => parse_shared_strings(&xml)?,
        None => Vec::new(),
    };

    let mut sheet_names: Vec<String> = (0..archive.len())
        .filter_map(|i| {
            let name = archive.by_index(i).ok()?.name().to_string();
            if name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml") {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    sheet_names.sort();

    if sheet_names.is_empty() {
        return Err(HarnessError::Validation(
            "XLSX contains no xl/worksheets/sheet*.xml".into(),
        ));
    }

    let mut sheets = Vec::with_capacity(sheet_names.len());
    for (idx, sheet_path) in sheet_names.iter().enumerate() {
        let Some(xml) = read_zip_text(&mut archive, sheet_path)? else {
            continue;
        };
        let rows = parse_xlsx_sheet(&xml, &shared)?;
        sheets.push(ParsedSheet {
            name: format!("Sheet{}", idx + 1),
            rows,
        });
    }

    Ok(ParsedSpreadsheet { sheets })
}

fn parse_xlsx_sheet(xml: &str, shared: &[String]) -> Result<Vec<Vec<String>>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut rows = Vec::new();
    let mut curr_row: Vec<String> = Vec::new();
    let mut cell_type = String::new();
    let mut in_v = false;
    let mut in_is_t = false;
    let mut cell_val = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if is_tag(e.name().as_ref(), b"row") {
                    curr_row.clear();
                } else if is_tag(e.name().as_ref(), b"c") {
                    cell_type.clear();
                    cell_val.clear();
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"t" {
                            cell_type = String::from_utf8_lossy(&attr.value).into_owned();
                        }
                    }
                } else if is_tag(e.name().as_ref(), b"v") {
                    in_v = true;
                } else if is_tag(e.name().as_ref(), b"t") {
                    in_is_t = true;
                }
            }
            Ok(Event::End(ref e)) => {
                if is_tag(e.name().as_ref(), b"v") {
                    in_v = false;
                } else if is_tag(e.name().as_ref(), b"t") {
                    in_is_t = false;
                } else if is_tag(e.name().as_ref(), b"c") {
                    let resolved = if cell_type == "s" {
                        let idx: usize = cell_val.trim().parse().unwrap_or(usize::MAX);
                        shared.get(idx).cloned().unwrap_or_default()
                    } else {
                        cell_val.clone()
                    };
                    curr_row.push(resolved);
                    cell_val.clear();
                } else if is_tag(e.name().as_ref(), b"row") {
                    rows.push(std::mem::take(&mut curr_row));
                }
            }
            Ok(Event::Text(e)) if in_v || in_is_t => {
                let decoded = e
                    .unescape()
                    .map_err(|err| HarnessError::Validation(format!("xlsx text: {err}")))?;
                cell_val.push_str(&decoded);
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(HarnessError::Validation(format!(
                    "XLSX sheet XML parse error: {e}"
                )));
            }
            _ => {}
        }
    }
    Ok(rows)
}

/// Generates an editable `.xlsx` workbook archive with inline strings (`t="inlineStr"`).
pub fn write_xlsx_bytes(sheets: &[ParsedSheet]) -> Result<Vec<u8>> {
    if sheets.is_empty() {
        return Err(HarnessError::Validation(
            "write_xlsx_bytes requires at least one sheet".into(),
        ));
    }
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        let mut ct = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
"#,
        );
        for idx in 0..sheets.len() {
            ct.push_str(&format!(
                r#"  <Override PartName="/xl/worksheets/sheet{}.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
"#,
                idx + 1
            ));
        }
        ct.push_str("</Types>");
        zip.start_file("[Content_Types].xml", opts)
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        zip.write_all(ct.as_bytes())
            .map_err(|e| HarnessError::Io(e.to_string()))?;

        zip.start_file("_rels/.rels", opts)
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
        )
        .map_err(|e| HarnessError::Io(e.to_string()))?;

        let mut wb = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
"#,
        );
        let mut rels = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
"#,
        );
        for (idx, s) in sheets.iter().enumerate() {
            let n = idx + 1;
            wb.push_str(&format!(
                "    <sheet name=\"{}\" sheetId=\"{n}\" r:id=\"rId{n}\"/>\n",
                xml_escape(&s.name)
            ));
            rels.push_str(&format!(
                "  <Relationship Id=\"rId{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{n}.xml\"/>\n"
            ));
        }
        wb.push_str("  </sheets>\n</workbook>");
        rels.push_str("</Relationships>");

        zip.start_file("xl/workbook.xml", opts)
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        zip.write_all(wb.as_bytes())
            .map_err(|e| HarnessError::Io(e.to_string()))?;

        zip.start_file("xl/_rels/workbook.xml.rels", opts)
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        zip.write_all(rels.as_bytes())
            .map_err(|e| HarnessError::Io(e.to_string()))?;

        for (idx, sheet) in sheets.iter().enumerate() {
            let mut sheet_xml = String::from(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
"#,
            );
            for (r_idx, row) in sheet.rows.iter().enumerate() {
                let row_num = r_idx + 1;
                sheet_xml.push_str(&format!("<row r=\"{row_num}\">"));
                for (c_idx, cell) in row.iter().enumerate() {
                    let col = col_letters(c_idx);
                    sheet_xml.push_str(&format!(
                        "<c r=\"{col}{row_num}\" t=\"inlineStr\"><is><t>{}</t></is></c>",
                        xml_escape(cell)
                    ));
                }
                sheet_xml.push_str("</row>\n");
            }
            sheet_xml.push_str("</sheetData></worksheet>");
            zip.start_file(format!("xl/worksheets/sheet{}.xml", idx + 1), opts)
                .map_err(|e| HarnessError::Io(e.to_string()))?;
            zip.write_all(sheet_xml.as_bytes())
                .map_err(|e| HarnessError::Io(e.to_string()))?;
        }
        zip.finish().map_err(|e| HarnessError::Io(e.to_string()))?;
    }
    Ok(cursor.into_inner())
}

fn col_letters(mut idx: usize) -> String {
    let mut s = Vec::new();
    loop {
        s.push((b'A' + (idx % 26) as u8) as char);
        if idx < 26 {
            break;
        }
        idx = idx / 26 - 1;
    }
    s.into_iter().rev().collect()
}

fn xml_escape(input: &str) -> String {
    let mut w = Writer::new(Vec::new());
    let _ = w.write_event(Event::Text(quick_xml::events::BytesText::new(input)));
    String::from_utf8(w.into_inner()).unwrap_or_default()
}

/// Safely reads a `.docx` document (`word/document.xml` paragraphs), rejecting macros and XXE.
pub fn parse_docx_bytes(bytes: &[u8]) -> Result<ParsedDocument> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| HarnessError::Validation(format!("invalid DOCX zip: {e}")))?;
    check_ooxml_safety(&mut archive)?;

    if let Some(ct) = read_zip_text(&mut archive, "[Content_Types].xml")?
        && ct.to_ascii_lowercase().contains("macroenabled")
    {
        return Err(HarnessError::PolicyDenied(
            "macro-enabled word document content type rejected".into(),
        ));
    }

    let xml = read_zip_text(&mut archive, "word/document.xml")?
        .ok_or_else(|| HarnessError::Validation("DOCX archive missing word/document.xml".into()))?;

    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(false);
    let mut paragraphs = Vec::new();
    let mut in_p = false;
    let mut in_t = false;
    let mut curr_p = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if is_tag(e.name().as_ref(), b"p") {
                    in_p = true;
                    curr_p.clear();
                } else if in_p && is_tag(e.name().as_ref(), b"t") {
                    in_t = true;
                }
            }
            Ok(Event::End(ref e)) => {
                if is_tag(e.name().as_ref(), b"t") {
                    in_t = false;
                } else if is_tag(e.name().as_ref(), b"p") {
                    in_p = false;
                    let trimmed = curr_p.trim();
                    if !trimmed.is_empty() {
                        paragraphs.push(trimmed.to_string());
                    }
                    curr_p.clear();
                }
            }
            Ok(Event::Text(e)) if in_p && in_t => {
                let decoded = e
                    .unescape()
                    .map_err(|err| HarnessError::Validation(format!("docx text: {err}")))?;
                curr_p.push_str(&decoded);
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(HarnessError::Validation(format!(
                    "DOCX XML parse error: {e}"
                )));
            }
            _ => {}
        }
    }

    Ok(ParsedDocument { paragraphs })
}

/// Generates an editable `.docx` WordprocessingML archive cleanly.
pub fn write_docx_bytes(title: &str, paragraphs: &[String]) -> Result<Vec<u8>> {
    if title.trim().is_empty() && paragraphs.is_empty() {
        return Err(HarnessError::Validation(
            "write_docx_bytes requires non-empty title or paragraphs".into(),
        ));
    }
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        zip.start_file("[Content_Types].xml", opts)
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#,
        )
        .map_err(|e| HarnessError::Io(e.to_string()))?;

        zip.start_file("_rels/.rels", opts)
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#,
        )
        .map_err(|e| HarnessError::Io(e.to_string()))?;

        let mut doc_xml = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
"#,
        );
        if !title.trim().is_empty() {
            doc_xml.push_str(&format!(
                "<w:p><w:r><w:t>{}</w:t></w:r></w:p>\n",
                xml_escape(title)
            ));
        }
        for p in paragraphs {
            doc_xml.push_str(&format!(
                "<w:p><w:r><w:t>{}</w:t></w:r></w:p>\n",
                xml_escape(p)
            ));
        }
        doc_xml.push_str("</w:body></w:document>");

        zip.start_file("word/document.xml", opts)
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        zip.write_all(doc_xml.as_bytes())
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        zip.finish().map_err(|e| HarnessError::Io(e.to_string()))?;
    }
    Ok(cursor.into_inner())
}

/// Safely extracts plain text from uncompressed and FlateDecode PDF streams while rejecting
/// JavaScript / OpenAction / Launch active exploits.
pub fn parse_pdf_bytes(bytes: &[u8]) -> Result<ParsedPdf> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(HarnessError::Validation("invalid PDF header".into()));
    }
    if bytes.len() > MAX_UNCOMPRESSED_BYTES {
        return Err(HarnessError::PolicyDenied(
            "PDF exceeds safe maximum intake size".into(),
        ));
    }

    let lossy = String::from_utf8_lossy(bytes);
    for forbidden in [
        "/JavaScript",
        "/JS ",
        "/JS\n",
        "/JS\r",
        "/Launch",
        "/OpenAction",
        "/AA ",
    ] {
        if lossy.contains(forbidden) {
            return Err(HarnessError::PolicyDenied(format!(
                "active PDF action/script construct '{forbidden}' rejected"
            )));
        }
    }

    let mut extracted = String::new();
    let mut rest = bytes;
    while let Some(pos) = find_subslice(rest, b"stream") {
        let after_kw = &rest[pos + 6..];
        let stream_start = if after_kw.starts_with(b"\r\n") {
            2
        } else if after_kw.starts_with(b"\n") || after_kw.starts_with(b"\r") {
            1
        } else {
            rest = after_kw;
            continue;
        };
        let content_and_tail = &after_kw[stream_start..];
        let Some(end_pos) = find_subslice(content_and_tail, b"endstream") else {
            break;
        };
        let raw_stream = &content_and_tail[..end_pos];

        // Try zlib decompression first; fall back to raw text operators.
        let mut decompressed = Vec::new();
        let stream_text = if ZlibDecoder::new(raw_stream)
            .take(MAX_UNCOMPRESSED_BYTES as u64)
            .read_to_end(&mut decompressed)
            .is_ok()
            && !decompressed.is_empty()
        {
            String::from_utf8_lossy(&decompressed).into_owned()
        } else {
            String::from_utf8_lossy(raw_stream).into_owned()
        };

        extract_pdf_text_operators(&stream_text, &mut extracted);
        rest = &content_and_tail[end_pos + 9..];
    }

    Ok(ParsedPdf {
        text: extracted.trim().to_string(),
    })
}

/// Builds a valid minimal `%PDF-1.4` document for round-trip tests and lightweight exports.
pub fn build_minimal_pdf_bytes(lines: &[&str]) -> Vec<u8> {
    let mut stream = String::from("BT\n/F1 12 Tf\n72 720 Td\n");
    for line in lines {
        let escaped = line
            .replace('\\', "\\\\")
            .replace('(', "\\(")
            .replace(')', "\\)");
        stream.push_str(&format!("({escaped}) Tj\n0 -14 Td\n"));
    }
    stream.push_str("ET\n");
    let body = format!(
        "%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
         2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
         3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R >> endobj\n\
         4 0 obj << /Length {} >>\nstream\n{}endstream\nendobj\n%%EOF\n",
        stream.len(),
        stream
    );
    body.into_bytes()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn extract_pdf_text_operators(stream: &str, out: &mut String) {
    let bytes = stream.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            i += 1;
            let mut literal = String::new();
            let mut escaped = false;
            while i < bytes.len() {
                let b = bytes[i];
                i += 1;
                if escaped {
                    literal.push(b as char);
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b')' {
                    break;
                } else {
                    literal.push(b as char);
                }
            }
            if !literal.is_empty() {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push(' ');
                }
                out.push_str(&literal);
            }
        } else {
            if i + 2 < bytes.len() && &bytes[i..i + 2] == b"Tj" {
                out.push('\n');
            }
            i += 1;
        }
    }
}
