use quick_xml::{
    events::{BytesEnd, BytesStart, BytesText, Event},
    Reader, Writer, XmlVersion,
};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufReader, BufWriter, Cursor, Read, Write},
    path::Path,
};
use zip::{ZipArchive, ZipWriter};

#[derive(Debug, Clone)]
pub struct CellTranslation<'a> {
    pub sheet_name: &'a str,
    pub coordinate: &'a str,
    pub translated: &'a str,
}

#[derive(Debug)]
struct SheetMeta {
    name: String,
    sheet_id: String,
    zip_path: String,
}

#[derive(Debug)]
struct WorkbookPackageMeta {
    sheets: Vec<SheetMeta>,
    shared_strings_rel: Option<String>,
    calc_chain_rel: Option<String>,
}

#[derive(Debug)]
struct SharedStringsInfo {
    zip_path: String,
    raw_bytes: Vec<u8>,
    existing_count: usize,
    run_rprs: HashMap<usize, Vec<u8>>,
}

struct SharedStringAppender {
    start_index: usize,
    new_entries: Vec<(String, Option<Vec<u8>>)>,
    dedup: HashMap<(String, Option<Vec<u8>>), usize>,
    added_refs: usize,
}

impl SharedStringAppender {
    fn new(start_index: usize) -> Self {
        Self {
            start_index,
            new_entries: Vec::new(),
            dedup: HashMap::new(),
            added_refs: 0,
        }
    }

    fn intern(&mut self, text: String, rpr: Option<Vec<u8>>, was_shared: bool) -> usize {
        if !was_shared {
            self.added_refs += 1;
        }
        let key = (text, rpr);
        if let Some(&existing) = self.dedup.get(&key) {
            return existing;
        }
        let index = self.start_index + self.new_entries.len();
        self.new_entries.push(key.clone());
        self.dedup.insert(key, index);
        index
    }
}

/// Writes a translated copy of `input_path` to `output_path` while preserving
/// every non-translated part of the OOXML package (styles, borders, colors,
/// themes, drawings, column widths, row heights, merged cells, formulas, etc.)
/// byte-for-byte.
pub fn write_translated_xlsx(
    input_path: &Path,
    output_path: &Path,
    translations: &[CellTranslation<'_>],
) -> Result<(), String> {
    let input_file =
        File::open(input_path).map_err(|e| format!("Unable to open input workbook: {e}"))?;
    let mut archive = ZipArchive::new(BufReader::new(input_file))
        .map_err(|e| format!("Unable to read input .xlsx archive: {e}"))?;

    let mut entry_lookup = HashMap::<String, String>::with_capacity(archive.len());
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|e| format!("Unable to inspect .xlsx entry: {e}"))?;
        let name = entry.name().to_string();
        entry_lookup.insert(normalize_zip_key(&name), name);
    }

    let WorkbookPackageMeta {
        sheets,
        shared_strings_rel,
        calc_chain_rel,
    } = parse_workbook_package(&mut archive, &entry_lookup)?;

    let mut sheet_by_name = HashMap::<&str, &SheetMeta>::new();
    for sheet in &sheets {
        sheet_by_name.insert(sheet.name.as_str(), sheet);
    }

    let mut targets_by_sheet = HashMap::<String, HashMap<String, String>>::new();
    for item in translations {
        let meta = sheet_by_name
            .get(item.sheet_name)
            .ok_or_else(|| format!("Sheet '{}' was not found in workbook.xml", item.sheet_name))?;
        targets_by_sheet
            .entry(meta.zip_path.clone())
            .or_default()
            .insert(
                item.coordinate.trim().to_ascii_uppercase(),
                sanitize_xml_text(item.translated),
            );
    }

    let mut shared_strings = if let Some(path) = shared_strings_rel
        .as_deref()
        .and_then(|p| find_entry_name(&entry_lookup, p))
        .or_else(|| find_entry_name(&entry_lookup, "xl/sharedStrings.xml"))
    {
        let bytes = read_zip_bytes(&mut archive, &path)?;
        let (existing_count, run_rprs) = inspect_shared_strings(&bytes)?;
        Some(SharedStringsInfo {
            zip_path: path,
            raw_bytes: bytes,
            existing_count,
            run_rprs,
        })
    } else {
        None
    };

    let mut appender = shared_strings
        .as_ref()
        .map(|info| SharedStringAppender::new(info.existing_count));
    let mut patched_files = HashMap::<String, Vec<u8>>::new();
    let mut overwritten_formulas = HashSet::<(String, String)>::new();

    for sheet in &sheets {
        let Some(cell_targets) = targets_by_sheet.get(&sheet.zip_path) else {
            continue;
        };
        if cell_targets.is_empty() {
            continue;
        }
        let sheet_bytes = read_zip_bytes(&mut archive, &sheet.zip_path)?;
        let patch_result = patch_worksheet_xml(
            &sheet_bytes,
            cell_targets,
            shared_strings.as_ref().map(|info| &info.run_rprs),
            appender.as_mut(),
        )?;
        for coord in patch_result.overwritten_formulas {
            overwritten_formulas.insert((sheet.sheet_id.clone(), coord));
        }
        patched_files.insert(sheet.zip_path.clone(), patch_result.bytes);
    }

    if let (Some(info), Some(appender)) = (shared_strings.take(), appender) {
        if !appender.new_entries.is_empty() {
            let updated_sst = patch_shared_strings_xml(
                &info.raw_bytes,
                info.existing_count,
                appender.added_refs,
                &appender.new_entries,
            )?;
            patched_files.insert(info.zip_path, updated_sst);
        }
    }

    if !overwritten_formulas.is_empty() {
        if let Some(calc_path) = calc_chain_rel
            .as_deref()
            .and_then(|p| find_entry_name(&entry_lookup, p))
            .or_else(|| find_entry_name(&entry_lookup, "xl/calcChain.xml"))
        {
            let calc_bytes = read_zip_bytes(&mut archive, &calc_path)?;
            let updated_calc = patch_calc_chain_xml(&calc_bytes, &overwritten_formulas)?;
            patched_files.insert(calc_path, updated_calc);
        }
    }

    let output_file =
        File::create(output_path).map_err(|e| format!("Unable to create output workbook: {e}"))?;
    let mut writer = ZipWriter::new(BufWriter::new(output_file));

    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|e| format!("Unable to read .xlsx entry: {e}"))?;
        let name = entry.name().to_string();
        if let Some(replacement) = patched_files.remove(&name) {
            let options = entry
                .options()
                .large_file((replacement.len() as u64) > u32::MAX as u64);
            drop(entry);
            writer
                .start_file(&name, options)
                .map_err(|e| format!("Unable to write patched '{name}': {e}"))?;
            writer
                .write_all(&replacement)
                .map_err(|e| format!("Unable to write bytes for '{name}': {e}"))?;
        } else {
            writer
                .raw_copy_file(entry)
                .map_err(|e| format!("Unable to copy '{name}' to output workbook: {e}"))?;
        }
    }

    writer
        .finish()
        .map_err(|e| format!("Unable to finalize output .xlsx archive: {e}"))?;
    Ok(())
}

fn normalize_zip_key(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}

fn find_entry_name(lookup: &HashMap<String, String>, path: &str) -> Option<String> {
    lookup.get(&normalize_zip_key(path)).cloned()
}

fn read_zip_bytes(
    archive: &mut ZipArchive<BufReader<File>>,
    name: &str,
) -> Result<Vec<u8>, String> {
    let mut file = archive
        .by_name(name)
        .map_err(|e| format!("Missing '{name}' in workbook: {e}"))?;
    let mut bytes = Vec::with_capacity(file.size() as usize);
    file.read_to_end(&mut bytes)
        .map_err(|e| format!("Unable to read '{name}': {e}"))?;
    Ok(bytes)
}

fn resolve_opc_target(base_dir: &str, target: &str) -> String {
    let normalized = target.trim().replace('\\', "/");
    let mut parts: Vec<&str> = if normalized.starts_with('/') || base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for segment in normalized.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn sanitize_xml_text(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            matches!(c, '\t' | '\n' | '\r')
                || (' '..='\u{D7FF}').contains(&c)
                || ('\u{E000}'..='\u{FFFD}').contains(&c)
                || ('\u{10000}'..='\u{10FFFF}').contains(&c)
        })
        .collect()
}

fn parse_workbook_package(
    archive: &mut ZipArchive<BufReader<File>>,
    entry_lookup: &HashMap<String, String>,
) -> Result<WorkbookPackageMeta, String> {
    let workbook_rels_path = find_entry_name(entry_lookup, "xl/_rels/workbook.xml.rels")
        .ok_or_else(|| "Missing xl/_rels/workbook.xml.rels in workbook".to_string())?;
    let workbook_path = find_entry_name(entry_lookup, "xl/workbook.xml")
        .ok_or_else(|| "Missing xl/workbook.xml in workbook".to_string())?;

    let rels_bytes = read_zip_bytes(archive, &workbook_rels_path)?;
    let mut rel_targets = HashMap::<String, String>::new();
    let mut shared_strings_rel = None;
    let mut calc_chain_rel = None;

    let mut rel_reader = Reader::from_reader(rels_bytes.as_slice());
    rel_reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    loop {
        match rel_reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if e.local_name().as_ref() == b"Relationship" =>
            {
                let mut id = None;
                let mut target = None;
                let mut rel_type = None;
                for attr in e.attributes().with_checks(false).flatten() {
                    let key = attr.key.local_name();
                    let val = attr
                        .decoded_and_normalized_value(XmlVersion::Implicit1_0, rel_reader.decoder())
                        .map_err(|err| format!("Invalid relationship attribute: {err}"))?;
                    match key.as_ref() {
                        b"Id" => id = Some(val.into_owned()),
                        b"Target" => target = Some(val.into_owned()),
                        b"Type" => rel_type = Some(val.into_owned()),
                        _ => {}
                    }
                }
                if let (Some(id), Some(target)) = (id, target) {
                    let resolved = resolve_opc_target("xl", &target);
                    if let Some(kind) = rel_type {
                        let lower = kind.to_ascii_lowercase();
                        if lower.ends_with("/sharedstrings") {
                            shared_strings_rel = Some(resolved.clone());
                        } else if lower.ends_with("/calcchain") {
                            calc_chain_rel = Some(resolved.clone());
                        }
                    }
                    rel_targets.insert(id, resolved);
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(format!("Unable to parse workbook relationships: {err}")),
            _ => {}
        }
        buf.clear();
    }

    let wb_bytes = read_zip_bytes(archive, &workbook_path)?;
    let mut wb_reader = Reader::from_reader(wb_bytes.as_slice());
    wb_reader.config_mut().trim_text(false);
    let mut sheets = Vec::new();
    buf.clear();
    loop {
        match wb_reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if e.local_name().as_ref() == b"sheet" =>
            {
                let mut name = None;
                let mut sheet_id = None;
                let mut r_id = None;
                let mut fallback_id = None;
                for attr in e.attributes().with_checks(false).flatten() {
                    let val = attr
                        .decoded_and_normalized_value(XmlVersion::Implicit1_0, wb_reader.decoder())
                        .map_err(|err| format!("Invalid workbook sheet attribute: {err}"))?;
                    if attr.key.as_ref() == b"r:id" {
                        r_id = Some(val.into_owned());
                    } else {
                        match attr.key.local_name().as_ref() {
                            b"name" => name = Some(val.into_owned()),
                            b"sheetId" => sheet_id = Some(val.into_owned()),
                            b"id" => fallback_id = Some(val.into_owned()),
                            _ => {}
                        }
                    }
                }
                if let (Some(name), Some(rid)) = (name, r_id.or(fallback_id)) {
                    let rel_target = rel_targets.get(&rid).ok_or_else(|| {
                        format!("Workbook sheet '{name}' references missing relationship '{rid}'")
                    })?;
                    let zip_path = find_entry_name(entry_lookup, rel_target).ok_or_else(|| {
                        format!("Worksheet target '{rel_target}' for sheet '{name}' is missing")
                    })?;
                    sheets.push(SheetMeta {
                        name,
                        sheet_id: sheet_id.unwrap_or_default(),
                        zip_path,
                    });
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(format!("Unable to parse xl/workbook.xml: {err}")),
            _ => {}
        }
        buf.clear();
    }

    Ok(WorkbookPackageMeta {
        sheets,
        shared_strings_rel,
        calc_chain_rel,
    })
}

fn inspect_shared_strings(bytes: &[u8]) -> Result<(usize, HashMap<usize, Vec<u8>>), String> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut count = 0usize;
    let mut run_rprs = HashMap::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(ref e)) if e.local_name().as_ref() == b"si" => {
                count += 1;
            }
            Ok(Event::Start(ref e)) if e.local_name().as_ref() == b"si" => {
                let si_idx = count;
                count += 1;
                if let Some(uniform_rpr) = read_uniform_rpr_until(&mut reader, b"si")? {
                    run_rprs.insert(si_idx, uniform_rpr);
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(format!("Unable to parse xl/sharedStrings.xml: {err}")),
            _ => {}
        }
        buf.clear();
    }
    Ok((count, run_rprs))
}

fn read_uniform_rpr_until(
    reader: &mut Reader<&[u8]>,
    end_local_name: &[u8],
) -> Result<Option<Vec<u8>>, String> {
    let mut buf = Vec::new();
    let mut run_count = 0usize;
    let mut uniform_rpr: Option<Option<Vec<u8>>> = None;
    let mut current_run_rpr: Option<Vec<u8>> = None;
    let mut in_run = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"r" {
                    run_count += 1;
                    current_run_rpr = None;
                    in_run = true;
                } else if in_run && local.as_ref() == b"rPr" {
                    current_run_rpr = Some(capture_element(reader, e, false)?);
                }
            }
            Ok(Event::Empty(ref e)) if in_run && e.local_name().as_ref() == b"rPr" => {
                current_run_rpr = Some(capture_element(reader, e, true)?);
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"r" {
                    if run_count == 1 {
                        uniform_rpr = Some(current_run_rpr.take());
                    } else if uniform_rpr.as_ref() != Some(&current_run_rpr) {
                        uniform_rpr = Some(None);
                    }
                    current_run_rpr = None;
                    in_run = false;
                } else if local.as_ref() == end_local_name {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(format!("Unable to inspect rich text run properties: {err}")),
            _ => {}
        }
        buf.clear();
    }

    Ok(match (run_count, uniform_rpr) {
        (n, Some(Some(rpr))) if n >= 1 => Some(rpr),
        _ => None,
    })
}

fn capture_element(
    reader: &mut Reader<&[u8]>,
    start: &BytesStart<'_>,
    is_empty: bool,
) -> Result<Vec<u8>, String> {
    let mut writer = Writer::new(Cursor::new(Vec::new()));
    if is_empty {
        writer
            .write_event(Event::Empty(start.borrow()))
            .map_err(|e| format!("XML capture error: {e}"))?;
        return Ok(writer.into_inner().into_inner());
    }
    writer
        .write_event(Event::Start(start.borrow()))
        .map_err(|e| format!("XML capture error: {e}"))?;
    let mut depth = 1usize;
    let mut buf = Vec::new();
    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("XML capture read error: {e}"))?;
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            Event::Eof => break,
            _ => {}
        }
        writer
            .write_event(event)
            .map_err(|e| format!("XML capture write error: {e}"))?;
        buf.clear();
        if depth == 0 {
            break;
        }
    }
    Ok(writer.into_inner().into_inner())
}

struct SheetPatchOutput {
    bytes: Vec<u8>,
    overwritten_formulas: Vec<String>,
}

struct CellBodyInfo {
    orig_shared_idx: Option<usize>,
    inline_rpr: Option<Vec<u8>>,
    had_formula: bool,
}

fn inspect_cell_body(reader: &mut Reader<&[u8]>, is_shared: bool) -> Result<CellBodyInfo, String> {
    let mut buf = Vec::new();
    let mut orig_shared_idx = None;
    let mut inline_rpr = None;
    let mut had_formula = false;
    let mut in_v = false;
    let mut v_text = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"v" => {
                    in_v = true;
                    v_text.clear();
                }
                b"f" => {
                    had_formula = true;
                }
                b"is" => {
                    inline_rpr = read_uniform_rpr_until(reader, b"is")?;
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"f" {
                    had_formula = true;
                }
            }
            Ok(Event::Text(ref e)) if in_v && is_shared => {
                let text = e
                    .decode()
                    .map_err(|err| format!("Invalid shared string reference: {err}"))?;
                v_text.push_str(text.as_ref());
            }
            Ok(Event::End(ref e)) => match e.local_name().as_ref() {
                b"v" => {
                    if is_shared {
                        orig_shared_idx = v_text.trim().parse::<usize>().ok();
                    }
                    in_v = false;
                }
                b"c" => break,
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(err) => return Err(format!("Unable to read worksheet cell: {err}")),
            _ => {}
        }
        buf.clear();
    }

    Ok(CellBodyInfo {
        orig_shared_idx,
        inline_rpr,
        had_formula,
    })
}

fn tag_with_prefix(prefix: &str, local: &str) -> String {
    if prefix.is_empty() {
        local.to_string()
    } else {
        format!("{prefix}:{local}")
    }
}

fn element_prefix(e: &BytesStart<'_>) -> String {
    let full = e.name();
    let local = e.local_name();
    let full_bytes = full.as_ref();
    let local_bytes = local.as_ref();
    if full_bytes.len() > local_bytes.len() + 1 {
        String::from_utf8_lossy(&full_bytes[..full_bytes.len() - local_bytes.len() - 1])
            .into_owned()
    } else {
        String::new()
    }
}

fn patch_worksheet_xml(
    bytes: &[u8],
    targets: &HashMap<String, String>,
    shared_rprs: Option<&HashMap<usize, Vec<u8>>>,
    mut appender: Option<&mut SharedStringAppender>,
) -> Result<SheetPatchOutput, String> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(bytes.len())));
    let mut buf = Vec::new();
    let mut overwritten_formulas = Vec::new();

    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("Unable to parse worksheet XML: {e}"))?;
        match event {
            Event::Eof => break,
            Event::Start(ref e) if e.local_name().as_ref() == b"c" => {
                let mut coord = None;
                let mut cell_type = None;
                for attr in e.attributes().with_checks(false).flatten() {
                    let key = attr.key.local_name();
                    if key.as_ref() == b"r" {
                        coord = Some(
                            attr.decoded_and_normalized_value(
                                XmlVersion::Implicit1_0,
                                reader.decoder(),
                            )
                            .map_err(|err| format!("Invalid cell ref: {err}"))?
                            .trim()
                            .to_ascii_uppercase(),
                        );
                    } else if key.as_ref() == b"t" {
                        cell_type = Some(
                            attr.decoded_and_normalized_value(
                                XmlVersion::Implicit1_0,
                                reader.decoder(),
                            )
                            .map_err(|err| format!("Invalid cell type: {err}"))?
                            .into_owned(),
                        );
                    }
                }

                if let Some(translated) = coord.as_deref().and_then(|c| targets.get(c)) {
                    let was_shared = cell_type.as_deref() == Some("s");
                    let body = inspect_cell_body(&mut reader, was_shared)?;
                    if body.had_formula {
                        if let Some(c) = coord.clone() {
                            overwritten_formulas.push(c);
                        }
                    }
                    let rpr = if was_shared {
                        body.orig_shared_idx
                            .and_then(|idx| shared_rprs.and_then(|map| map.get(&idx).cloned()))
                    } else {
                        body.inline_rpr
                    };
                    let prefix = element_prefix(e);
                    write_patched_cell(
                        &mut writer,
                        e,
                        &prefix,
                        translated,
                        rpr,
                        was_shared,
                        appender.as_deref_mut(),
                    )?;
                } else {
                    writer
                        .write_event(Event::Start(e.borrow()))
                        .map_err(|err| format!("Worksheet write error: {err}"))?;
                }
            }
            Event::Empty(ref e) if e.local_name().as_ref() == b"c" => {
                let mut coord = None;
                for attr in e.attributes().with_checks(false).flatten() {
                    if attr.key.local_name().as_ref() == b"r" {
                        coord = Some(
                            attr.decoded_and_normalized_value(
                                XmlVersion::Implicit1_0,
                                reader.decoder(),
                            )
                            .map_err(|err| format!("Invalid cell ref: {err}"))?
                            .trim()
                            .to_ascii_uppercase(),
                        );
                    }
                }
                if let Some(translated) = coord.as_deref().and_then(|c| targets.get(c)) {
                    let prefix = element_prefix(e);
                    write_patched_cell(
                        &mut writer,
                        e,
                        &prefix,
                        translated,
                        None,
                        false,
                        appender.as_deref_mut(),
                    )?;
                } else {
                    writer
                        .write_event(Event::Empty(e.borrow()))
                        .map_err(|err| format!("Worksheet write error: {err}"))?;
                }
            }
            other => {
                writer
                    .write_event(other)
                    .map_err(|err| format!("Worksheet write error: {err}"))?;
            }
        }
        buf.clear();
    }

    Ok(SheetPatchOutput {
        bytes: writer.into_inner().into_inner(),
        overwritten_formulas,
    })
}

fn write_patched_cell(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    orig_start: &BytesStart<'_>,
    prefix: &str,
    translated: &str,
    rpr: Option<Vec<u8>>,
    was_shared: bool,
    appender: Option<&mut SharedStringAppender>,
) -> Result<(), String> {
    let c_tag = tag_with_prefix(prefix, "c");
    let mut patched = BytesStart::new(c_tag.clone());
    for attr in orig_start.attributes().with_checks(false).flatten() {
        if attr.key.local_name().as_ref() != b"t" {
            patched.push_attribute(attr);
        }
    }

    if let Some(appender) = appender {
        let idx = appender.intern(translated.to_string(), rpr, was_shared);
        patched.push_attribute(("t", "s"));
        writer
            .write_event(Event::Start(patched))
            .map_err(|e| format!("Cell start write error: {e}"))?;
        let v_tag = tag_with_prefix(prefix, "v");
        writer
            .write_event(Event::Start(BytesStart::new(v_tag.clone())))
            .map_err(|e| format!("Cell <v> write error: {e}"))?;
        writer
            .write_event(Event::Text(BytesText::new(&idx.to_string())))
            .map_err(|e| format!("Cell index write error: {e}"))?;
        writer
            .write_event(Event::End(BytesEnd::new(v_tag)))
            .map_err(|e| format!("Cell </v> write error: {e}"))?;
        writer
            .write_event(Event::End(BytesEnd::new(c_tag)))
            .map_err(|e| format!("Cell end write error: {e}"))?;
    } else {
        patched.push_attribute(("t", "inlineStr"));
        writer
            .write_event(Event::Start(patched))
            .map_err(|e| format!("Cell start write error: {e}"))?;
        let is_tag = tag_with_prefix(prefix, "is");
        writer
            .write_event(Event::Start(BytesStart::new(is_tag.clone())))
            .map_err(|e| format!("Cell <is> write error: {e}"))?;
        write_text_runs(writer, prefix, translated, rpr.as_deref())?;
        writer
            .write_event(Event::End(BytesEnd::new(is_tag)))
            .map_err(|e| format!("Cell </is> write error: {e}"))?;
        writer
            .write_event(Event::End(BytesEnd::new(c_tag)))
            .map_err(|e| format!("Cell end write error: {e}"))?;
    }
    Ok(())
}

fn write_text_runs(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    prefix: &str,
    text: &str,
    rpr: Option<&[u8]>,
) -> Result<(), String> {
    let t_tag = tag_with_prefix(prefix, "t");
    let mut t_start = BytesStart::new(t_tag.clone());
    if text.starts_with(char::is_whitespace)
        || text.ends_with(char::is_whitespace)
        || text.contains('\n')
        || text.contains('\r')
    {
        t_start.push_attribute(("xml:space", "preserve"));
    }

    if let Some(rpr_bytes) = rpr {
        let r_tag = tag_with_prefix(prefix, "r");
        writer
            .write_event(Event::Start(BytesStart::new(r_tag.clone())))
            .map_err(|e| format!("Run <r> write error: {e}"))?;
        writer
            .get_mut()
            .write_all(rpr_bytes)
            .map_err(|e| format!("Run <rPr> write error: {e}"))?;
        writer
            .write_event(Event::Start(t_start))
            .map_err(|e| format!("Text <t> write error: {e}"))?;
        writer
            .write_event(Event::Text(BytesText::new(text)))
            .map_err(|e| format!("Text content write error: {e}"))?;
        writer
            .write_event(Event::End(BytesEnd::new(t_tag)))
            .map_err(|e| format!("Text </t> write error: {e}"))?;
        writer
            .write_event(Event::End(BytesEnd::new(r_tag)))
            .map_err(|e| format!("Run </r> write error: {e}"))?;
    } else {
        writer
            .write_event(Event::Start(t_start))
            .map_err(|e| format!("Text <t> write error: {e}"))?;
        writer
            .write_event(Event::Text(BytesText::new(text)))
            .map_err(|e| format!("Text content write error: {e}"))?;
        writer
            .write_event(Event::End(BytesEnd::new(t_tag)))
            .map_err(|e| format!("Text </t> write error: {e}"))?;
    }
    Ok(())
}

fn patch_shared_strings_xml(
    bytes: &[u8],
    existing_count: usize,
    added_refs: usize,
    new_entries: &[(String, Option<Vec<u8>>)],
) -> Result<Vec<u8>, String> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(bytes.len() + 1024)));
    let mut buf = Vec::new();
    let new_unique = existing_count + new_entries.len();
    let decoder = reader.decoder();

    let build_updated_sst = |e: &BytesStart<'_>| -> Result<BytesStart<'static>, String> {
        let sst_name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
        let mut updated = BytesStart::new(sst_name).into_owned();
        let mut saw_unique = false;
        for attr in e.attributes().with_checks(false).flatten() {
            let key = attr.key.local_name();
            if key.as_ref() == b"count" {
                let old_count = attr
                    .decoded_and_normalized_value(XmlVersion::Implicit1_0, decoder)
                    .map_err(|err| format!("Invalid <sst> count: {err}"))?
                    .trim()
                    .parse::<usize>()
                    .unwrap_or(existing_count);
                let new_count = old_count.saturating_add(added_refs).max(new_unique);
                updated.push_attribute(("count", new_count.to_string().as_str()));
            } else if key.as_ref() == b"uniqueCount" {
                saw_unique = true;
                updated.push_attribute(("uniqueCount", new_unique.to_string().as_str()));
            } else {
                updated.push_attribute(attr);
            }
        }
        if !saw_unique {
            updated.push_attribute(("uniqueCount", new_unique.to_string().as_str()));
        }
        Ok(updated)
    };

    let write_new_entries =
        |writer: &mut Writer<Cursor<Vec<u8>>>, prefix: &str| -> Result<(), String> {
            let si_tag = tag_with_prefix(prefix, "si");
            for (text, rpr) in new_entries {
                writer
                    .write_event(Event::Start(BytesStart::new(si_tag.clone())))
                    .map_err(|e| format!("SharedString <si> write error: {e}"))?;
                write_text_runs(writer, prefix, text, rpr.as_deref())?;
                writer
                    .write_event(Event::End(BytesEnd::new(si_tag.clone())))
                    .map_err(|e| format!("SharedString </si> write error: {e}"))?;
            }
            Ok(())
        };

    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("Unable to parse xl/sharedStrings.xml: {e}"))?;
        match event {
            Event::Eof => break,
            Event::Start(ref e) if e.local_name().as_ref() == b"sst" => {
                let updated = build_updated_sst(e)?;
                writer
                    .write_event(Event::Start(updated))
                    .map_err(|err| format!("SharedStrings write error: {err}"))?;
            }
            Event::Empty(ref e) if e.local_name().as_ref() == b"sst" => {
                let prefix = element_prefix(e);
                let sst_name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let updated = build_updated_sst(e)?;
                writer
                    .write_event(Event::Start(updated))
                    .map_err(|err| format!("SharedStrings write error: {err}"))?;
                write_new_entries(&mut writer, &prefix)?;
                writer
                    .write_event(Event::End(BytesEnd::new(sst_name)))
                    .map_err(|err| format!("SharedStrings end write error: {err}"))?;
            }
            Event::End(ref e) if e.local_name().as_ref() == b"sst" => {
                let full = e.name();
                let local = e.local_name();
                let prefix = if full.as_ref().len() > local.as_ref().len() + 1 {
                    String::from_utf8_lossy(
                        &full.as_ref()[..full.as_ref().len() - local.as_ref().len() - 1],
                    )
                    .into_owned()
                } else {
                    String::new()
                };
                write_new_entries(&mut writer, &prefix)?;
                writer
                    .write_event(Event::End(e.borrow()))
                    .map_err(|err| format!("SharedStrings end write error: {err}"))?;
            }
            other => {
                writer
                    .write_event(other)
                    .map_err(|err| format!("SharedStrings write error: {err}"))?;
            }
        }
        buf.clear();
    }

    Ok(writer.into_inner().into_inner())
}

fn patch_calc_chain_xml(
    bytes: &[u8],
    overwritten_formulas: &HashSet<(String, String)>,
) -> Result<Vec<u8>, String> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(bytes.len())));
    let mut buf = Vec::new();
    let mut current_sheet_id = String::new();
    let mut pending_sheet_id: Option<String> = None;

    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("Unable to parse xl/calcChain.xml: {e}"))?;
        match event {
            Event::Eof => break,
            Event::Empty(ref e) if e.local_name().as_ref() == b"c" => {
                let mut r = String::new();
                let mut explicit_i = None;
                for attr in e.attributes().with_checks(false).flatten() {
                    let key = attr.key.local_name();
                    let val = attr
                        .decoded_and_normalized_value(XmlVersion::Implicit1_0, reader.decoder())
                        .map_err(|err| format!("Invalid calcChain attribute: {err}"))?;
                    if key.as_ref() == b"r" {
                        r = val.trim().to_ascii_uppercase();
                    } else if key.as_ref() == b"i" {
                        explicit_i = Some(val.into_owned());
                    }
                }
                if let Some(ref i) = explicit_i {
                    current_sheet_id = i.clone();
                }
                if overwritten_formulas.contains(&(current_sheet_id.clone(), r)) {
                    if let Some(i) = explicit_i {
                        pending_sheet_id = Some(i);
                    }
                } else if let Some(inherited_i) =
                    pending_sheet_id.take().filter(|_| explicit_i.is_none())
                {
                    let tag_name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                    let mut updated = BytesStart::new(tag_name);
                    for attr in e.attributes().with_checks(false).flatten() {
                        updated.push_attribute(attr);
                    }
                    updated.push_attribute(("i", inherited_i.as_str()));
                    writer
                        .write_event(Event::Empty(updated))
                        .map_err(|err| format!("calcChain write error: {err}"))?;
                } else {
                    if explicit_i.is_some() {
                        pending_sheet_id = None;
                    }
                    writer
                        .write_event(Event::Empty(e.borrow()))
                        .map_err(|err| format!("calcChain write error: {err}"))?;
                }
            }
            other => {
                writer
                    .write_event(other)
                    .map_err(|err| format!("calcChain write error: {err}"))?;
            }
        }
        buf.clear();
    }

    Ok(writer.into_inner().into_inner())
}

#[cfg(test)]
mod tests {
    use super::{write_translated_xlsx, CellTranslation};
    use std::{
        collections::HashMap,
        fs::File,
        io::{Read, Write},
        path::PathBuf,
    };
    use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

    fn temp_xlsx_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "sbt-xlsx-{name}-{}-{}.xlsx",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ))
    }

    fn write_test_zip(path: &PathBuf, entries: &[(&str, &[u8])]) {
        let file = File::create(path).expect("create test xlsx");
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for (name, content) in entries {
            writer.start_file(*name, opts).expect("start zip entry");
            writer.write_all(content).expect("write zip entry");
        }
        writer.finish().expect("finish test zip");
    }

    fn read_zip_map(path: &PathBuf) -> HashMap<String, Vec<u8>> {
        let file = File::open(path).expect("open output xlsx");
        let mut archive = ZipArchive::new(file).expect("open output archive");
        let mut out = HashMap::new();
        for idx in 0..archive.len() {
            let mut entry = archive.by_index(idx).expect("read entry");
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).expect("read entry bytes");
            out.insert(entry.name().to_string(), buf);
        }
        out
    }

    #[test]
    fn preserves_all_styles_borders_colors_drawings_and_excluded_shared_strings() {
        let input = temp_xlsx_path("styled-in");
        let output = temp_xlsx_path("styled-out");

        let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/main">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>
  <Override PartName="/xl/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>
  <Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>
</Types>"#;

        let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;

        let workbook_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/package/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="Summary" sheetId="2" r:id="rId1"/>
  </sheets>
</workbook>"#;

        let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/>
  <Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/>
</Relationships>"#;

        let styles_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/package/2006/main">
  <fonts count="2">
    <font><sz val="11"/><color theme="1"/><name val="Calibri"/></font>
    <font><b/><sz val="12"/><color rgb="FFFFFFFF"/><name val="Meiryo"/></font>
  </fonts>
  <fills count="3">
    <fill><patternFill patternType="none"/></fill>
    <fill><patternFill patternType="gray125"/></fill>
    <fill><patternFill patternType="solid"><fgColor rgb="FF1F4E78"/><bgColor indexed="64"/></patternFill></fill>
  </fills>
  <borders count="2">
    <border><left/><right/><top/><bottom/><diagonal/></border>
    <border><left style="medium"><color rgb="FF00B050"/></left><right style="medium"><color rgb="FF00B050"/></right><top style="thin"><color theme="4" tint="-0.25"/></top><bottom style="double"><color rgb="FFFF0000"/></bottom><diagonal/></border>
  </borders>
  <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
  <cellXfs count="2">
    <xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>
    <xf numFmtId="0" fontId="1" fillId="2" borderId="1" xfId="0" applyFont="1" applyFill="1" applyBorder="1" applyAlignment="1"><alignment horizontal="center" vertical="center" wrapText="1"/></xf>
  </cellXfs>
  <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles>
</styleSheet>"#;

        let theme_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme"><a:themeElements/></a:theme>"#;

        let shared_strings = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<sst xmlns="http://schemas.openxmlformats.org/package/2006/main" count="3" uniqueCount="2">
  <si><t>保存</t></si>
  <si><r><rPr><b/><color rgb="FFFFCC00"/><sz val="14"/></rPr><t>重要</t></r></si>
</sst>"#
            .as_bytes();

        let sheet_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/package/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <cols><col min="1" max="3" width="24.5" customWidth="1"/></cols>
  <sheetData>
    <row r="1" ht="28" customHeight="1">
      <c r="A1" s="1" t="s"><v>0</v></c>
      <c r="B1" s="1" t="s"><v>0</v></c>
      <c r="C1" s="1"><f>1+1</f><v>2</v></c>
      <c r="D1" s="1"/>
    </row>
    <row r="2">
      <c r="A2" s="1" t="s"><v>1</v></c>
    </row>
  </sheetData>
  <mergeCells count="1"><mergeCell ref="A2:B2"/></mergeCells>
</worksheet>"#;

        let drawing_xml = br#"<xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing"/>"#;

        write_test_zip(
            &input,
            &[
                ("[Content_Types].xml", content_types),
                ("_rels/.rels", root_rels),
                ("xl/workbook.xml", workbook_xml),
                ("xl/_rels/workbook.xml.rels", workbook_rels),
                ("xl/styles.xml", styles_xml),
                ("xl/theme/theme1.xml", theme_xml),
                ("xl/sharedStrings.xml", shared_strings),
                ("xl/worksheets/sheet2.xml", sheet_xml),
                ("xl/drawings/drawing1.xml", drawing_xml),
            ],
        );

        let translations = vec![
            CellTranslation {
                sheet_name: "Summary",
                coordinate: "A1",
                translated: "Lưu & thoát",
            },
            CellTranslation {
                sheet_name: "Summary",
                coordinate: "A2",
                translated: "Quan trọng",
            },
        ];

        write_translated_xlsx(&input, &output, &translations).expect("patch xlsx");

        let out_entries = read_zip_map(&output);
        assert_eq!(out_entries["xl/styles.xml"], styles_xml);
        assert_eq!(out_entries["xl/theme/theme1.xml"], theme_xml);
        assert_eq!(out_entries["xl/drawings/drawing1.xml"], drawing_xml);

        let book = umya_spreadsheet::reader::xlsx::read(&output).expect("read patched workbook");
        let sheet = book.sheet_by_name("Summary").expect("Summary sheet");
        assert_eq!(sheet.cell("A1").unwrap().value(), "Lưu & thoát");
        // Untranslated cell B1 shared index 0 with A1 and must keep its original text.
        assert_eq!(sheet.cell("B1").unwrap().value(), "保存");
        assert_eq!(sheet.cell("A2").unwrap().value(), "Quan trọng");
        assert!(sheet.cell("C1").unwrap().is_formula());

        // Styles (fill, border, font) and sheet layout must remain intact.
        let a1_style = sheet.cell("A1").unwrap().style();
        assert_eq!(
            a1_style
                .fill()
                .unwrap()
                .pattern_fill()
                .unwrap()
                .foreground_color()
                .unwrap()
                .argb_str(),
            "FF1F4E78"
        );
        // `xl/styles.xml` is copied byte-for-byte above, and every translated cell keeps its original
        // `s="..."` style index pointing into `cellXfs` (fill, borders, font, alignment).
        assert_eq!(sheet.merge_cells().len(), 1);

        let patched_sheet =
            String::from_utf8(out_entries["xl/worksheets/sheet2.xml"].clone()).unwrap();
        assert!(patched_sheet.contains(r#"r="A1" s="1" t="s""#));
        assert!(patched_sheet.contains(r#"r="B1" s="1" t="s""#));
        assert!(patched_sheet.contains(r#"r="A2" s="1" t="s""#));
        assert!(patched_sheet.contains(r#"width="24.5" customWidth="1""#));
        assert!(patched_sheet.contains(r#"ht="28" customHeight="1""#));

        let patched_sst = String::from_utf8(out_entries["xl/sharedStrings.xml"].clone()).unwrap();
        assert!(patched_sst.contains("FFCC00"));
        assert!(patched_sst.contains("Lưu &amp; thoát"));

        let _ = std::fs::remove_file(&input);
        let _ = std::fs::remove_file(&output);
    }

    #[test]
    fn supports_inline_string_workbooks_without_shared_strings() {
        let input = temp_xlsx_path("inline-in");
        let output = temp_xlsx_path("inline-out");

        let workbook_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/package/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#;
        let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#;
        let sheet_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/package/2006/main">
  <sheetData><row r="1"><c r="A1" s="4" t="inlineStr"><is><t>Hello</t></is></c></row></sheetData>
</worksheet>"#;

        write_test_zip(
            &input,
            &[
                ("xl/workbook.xml", workbook_xml),
                ("xl/_rels/workbook.xml.rels", workbook_rels),
                ("xl/worksheets/sheet1.xml", sheet_xml),
            ],
        );

        write_translated_xlsx(
            &input,
            &output,
            &[CellTranslation {
                sheet_name: "Sheet1",
                coordinate: "A1",
                translated: " Xin chào\nDòng 2 ",
            }],
        )
        .expect("patch inlineStr xlsx");

        let out_entries = read_zip_map(&output);
        let sheet_out = String::from_utf8(out_entries["xl/worksheets/sheet1.xml"].clone()).unwrap();
        assert!(sheet_out.contains(r#"r="A1" s="4" t="inlineStr""#));
        assert!(sheet_out.contains(r#"xml:space="preserve""#));
        assert!(sheet_out.contains("Xin chào\nDòng 2"));

        let _ = std::fs::remove_file(&input);
        let _ = std::fs::remove_file(&output);
    }
}
