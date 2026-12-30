use crate::commands::{providers, settings::SettingsState};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tauri::{AppHandle, Emitter, State};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslateExcelRequest {
    pub task_id: String,
    pub input_path: String,
    pub output_path: String,
    pub source_lang: String,
    pub target_lang: String,
    pub engine: String,
    #[serde(default = "default_true")]
    pub skip_formulas: bool,
    #[serde(default = "default_true")]
    pub skip_product_codes: bool,
    #[serde(default)]
    pub excluded_sheets: Vec<String>,
    #[serde(default)]
    pub excluded_columns: Vec<String>,
    #[serde(default)]
    pub excluded_ranges: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslateExcelFolderRequest {
    pub task_id: String,
    pub input_dir: String,
    pub output_dir: String,
    pub source_lang: String,
    pub target_lang: String,
    pub engine: String,
    #[serde(default = "default_true")]
    pub skip_formulas: bool,
    #[serde(default = "default_true")]
    pub skip_product_codes: bool,
    #[serde(default)]
    pub excluded_columns: Vec<String>,
    #[serde(default)]
    pub excluded_ranges: Vec<String>,
    #[serde(default = "default_true")]
    pub recursive: bool,
    #[serde(default = "default_true")]
    pub skip_existing: bool,
}

static CANCELLED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
const GOOGLE_JOB_ITEMS: usize = 20;
const AI_JOB_ITEMS: usize = 20;
const AI_JOB_CHARACTERS: usize = 12_000;
const CHECKPOINT_VERSION: u32 = 1;

#[tauri::command]
pub fn cancel_excel_translation(task_id: String) -> Result<(), String> {
    CANCELLED
        .get_or_init(Default::default)
        .lock()
        .map_err(|e| e.to_string())?
        .insert(task_id);
    Ok(())
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslateExcelProgress {
    pub phase: &'static str,
    pub completed: usize,
    pub total: usize,
    pub translated: usize,
    pub skipped: usize,
    pub failed: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslateExcelResult {
    pub output_path: String,
    pub scanned: usize,
    pub translated: usize,
    pub skipped: usize,
    pub unique_texts: usize,
    pub failed: usize,
    pub errors: Vec<String>,
    pub log_path: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcelWorkbookInfo {
    pub sheets: Vec<String>,
    pub cells: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExcelFolderEntry {
    pub input_path: String,
    pub output_path: String,
    pub relative_path: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcelFolderInfo {
    pub input_dir: String,
    pub output_dir: String,
    pub same_folder: bool,
    pub count: usize,
    pub files: Vec<ExcelFolderEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslateExcelFolderProgress {
    pub phase: &'static str,
    pub file_index: usize,
    pub total_files: usize,
    pub current_file: String,
    pub file_completed: usize,
    pub file_total: usize,
    pub translated_files: usize,
    pub skipped_files: usize,
    pub failed_files: usize,
    pub translated_cells: usize,
    pub failed_cells: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderFileResult {
    pub relative_path: String,
    pub input_path: String,
    pub output_path: String,
    pub status: &'static str,
    pub translated: usize,
    pub skipped: usize,
    pub failed: usize,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslateExcelFolderResult {
    pub output_dir: String,
    pub total_files: usize,
    pub translated_files: usize,
    pub skipped_files: usize,
    pub failed_files: usize,
    pub translated_cells: usize,
    pub skipped_cells: usize,
    pub failed_cells: usize,
    pub errors: Vec<String>,
    pub files: Vec<FolderFileResult>,
}

#[tauri::command]
pub fn inspect_excel_folder(
    path: String,
    output_dir: Option<String>,
    target_lang: Option<String>,
    recursive: Option<bool>,
) -> Result<ExcelFolderInfo, String> {
    let input_root = PathBuf::from(&path);
    let output_root = output_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| input_root.clone());
    let target = target_lang
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("vi");
    let (same_folder, files) =
        collect_folder_workbooks(&input_root, &output_root, target, recursive.unwrap_or(true))?;
    Ok(ExcelFolderInfo {
        input_dir: input_root.to_string_lossy().into_owned(),
        output_dir: output_root.to_string_lossy().into_owned(),
        same_folder,
        count: files.len(),
        files,
    })
}

#[tauri::command]
pub fn inspect_excel_file(path: String) -> Result<ExcelWorkbookInfo, String> {
    let input = PathBuf::from(path);
    if !input.is_file() {
        return Err("Input Excel file does not exist".into());
    }
    let book = umya_spreadsheet::reader::xlsx::read(&input)
        .map_err(|e| format!("Unable to read Excel file: {e}"))?;
    Ok(ExcelWorkbookInfo {
        sheets: book
            .sheet_collection()
            .iter()
            .map(|s| s.name().to_string())
            .collect(),
        cells: book
            .sheet_collection()
            .iter()
            .map(|s| s.cells().len())
            .sum(),
    })
}

#[tauri::command]
pub fn has_excel_translation_checkpoint(output_path: String) -> bool {
    translation_checkpoint_path(Path::new(&output_path)).is_file()
}

#[derive(Debug)]
struct CellTarget {
    sheet_name: String,
    coordinate: String,
    source: String,
}

#[derive(Debug, PartialEq)]
struct CellRange {
    sheet: Option<String>,
    start_col: u32,
    end_col: u32,
    start_row: u32,
    end_row: u32,
}

impl CellRange {
    fn contains(&self, sheet: &str, column: u32, row: u32) -> bool {
        self.sheet
            .as_deref()
            .map(|expected| expected == sheet)
            .unwrap_or(true)
            && (self.start_col..=self.end_col).contains(&column)
            && (self.start_row..=self.end_row).contains(&row)
    }
}

#[derive(Clone)]
struct TranslationJobContext {
    source_lang: String,
    target_lang: String,
    connections: Vec<providers::ProviderConnection>,
    strategy: u8,
    policy: providers::TranslationPolicy,
}

#[derive(Debug, Deserialize, Serialize)]
struct TranslationCheckpoint {
    version: u32,
    signature: String,
    translations: HashMap<String, String>,
}

#[derive(Clone)]
struct FolderProgressScope {
    file_index: usize,
    total_files: usize,
    current_file: String,
    translated_files: usize,
    skipped_files: usize,
    failed_files: usize,
    translated_cells: usize,
    failed_cells: usize,
}

fn job_context_from_state(
    state: &State<'_, SettingsState>,
    engine: &str,
    source_lang: &str,
    target_lang: &str,
) -> Result<TranslationJobContext, String> {
    let settings = state.0.lock().map_err(|error| error.to_string())?;
    let strategy = settings
        .get("network_strategy")
        .and_then(|value| value.as_u64())
        .unwrap_or(0) as u8;
    let primary = providers::connection(&settings, engine)?;
    let mut connections = vec![primary];
    connections.extend(providers::fallback_connections(&settings, engine));
    let policy = providers::translation_policy(&settings);
    Ok(TranslationJobContext {
        source_lang: source_lang.to_string(),
        target_lang: target_lang.to_string(),
        connections,
        strategy,
        policy,
    })
}

#[tauri::command]
pub async fn translate_excel_file(
    request: TranslateExcelRequest,
    state: State<'_, SettingsState>,
    app: AppHandle,
) -> Result<TranslateExcelResult, String> {
    let task_id = request.task_id.clone();
    let job_context = job_context_from_state(
        &state,
        &request.engine,
        &request.source_lang,
        &request.target_lang,
    )?;
    let result = execute_workbook_translation(&request, false, job_context, |progress| {
        emit_progress_payload(&app, progress);
    })
    .await;
    clear_cancelled(&task_id);
    result
}

#[tauri::command]
pub async fn translate_excel_folder(
    request: TranslateExcelFolderRequest,
    state: State<'_, SettingsState>,
    app: AppHandle,
) -> Result<TranslateExcelFolderResult, String> {
    let job_context = job_context_from_state(
        &state,
        &request.engine,
        &request.source_lang,
        &request.target_lang,
    )?;
    execute_folder_translation(&request, job_context, |progress| {
        emit_folder_progress(&app, progress);
    })
    .await
}

async fn execute_folder_translation<F>(
    request: &TranslateExcelFolderRequest,
    job_context: TranslationJobContext,
    mut on_progress: F,
) -> Result<TranslateExcelFolderResult, String>
where
    F: FnMut(TranslateExcelFolderProgress),
{
    let input_root = PathBuf::from(&request.input_dir);
    let output_root = if request.output_dir.trim().is_empty() {
        input_root.clone()
    } else {
        PathBuf::from(&request.output_dir)
    };
    if !output_root.exists() {
        std::fs::create_dir_all(&output_root)
            .map_err(|error| format!("Unable to create output directory: {error}"))?;
    } else if !output_root.is_dir() {
        return Err("Output path is not a directory".into());
    }

    let (_, entries) = collect_folder_workbooks(
        &input_root,
        &output_root,
        &request.target_lang,
        request.recursive,
    )?;
    if entries.is_empty() {
        return Err("No eligible .xlsx files were found in the selected folder.".into());
    }

    let total_files = entries.len();
    let mut translated_files = 0usize;
    let mut skipped_files = 0usize;
    let mut failed_files = 0usize;
    let mut translated_cells = 0usize;
    let mut skipped_cells = 0usize;
    let mut failed_cells = 0usize;
    let mut errors = Vec::new();
    let mut files = Vec::with_capacity(total_files);

    let outcome: Result<(), String> = async {
        for (idx, entry) in entries.iter().enumerate() {
            if is_cancelled(&request.task_id)? {
                return Err("Folder translation cancelled.".into());
            }

            let out_path = Path::new(&entry.output_path);
            if request.skip_existing && out_path.exists() {
                skipped_files += 1;
                files.push(FolderFileResult {
                    relative_path: entry.relative_path.clone(),
                    input_path: entry.input_path.clone(),
                    output_path: entry.output_path.clone(),
                    status: "skipped",
                    translated: 0,
                    skipped: 0,
                    failed: 0,
                    error: None,
                });
                on_progress(TranslateExcelFolderProgress {
                    phase: "skipping",
                    file_index: idx + 1,
                    total_files,
                    current_file: entry.relative_path.clone(),
                    file_completed: 1,
                    file_total: 1,
                    translated_files,
                    skipped_files,
                    failed_files,
                    translated_cells,
                    failed_cells,
                });
                continue;
            }

            if let Some(parent) = out_path.parent() {
                if !parent.exists() {
                    std::fs::create_dir_all(parent).map_err(|error| {
                        format!(
                            "Unable to create output subfolder '{}': {error}",
                            parent.display()
                        )
                    })?;
                }
            }

            let scope = FolderProgressScope {
                file_index: idx + 1,
                total_files,
                current_file: entry.relative_path.clone(),
                translated_files,
                skipped_files,
                failed_files,
                translated_cells,
                failed_cells,
            };
            on_progress(TranslateExcelFolderProgress {
                phase: "reading",
                file_index: scope.file_index,
                total_files,
                current_file: scope.current_file.clone(),
                file_completed: 0,
                file_total: 0,
                translated_files,
                skipped_files,
                failed_files,
                translated_cells,
                failed_cells,
            });

            let single_request = TranslateExcelRequest {
                task_id: request.task_id.clone(),
                input_path: entry.input_path.clone(),
                output_path: entry.output_path.clone(),
                source_lang: request.source_lang.clone(),
                target_lang: request.target_lang.clone(),
                engine: request.engine.clone(),
                skip_formulas: request.skip_formulas,
                skip_product_codes: request.skip_product_codes,
                excluded_sheets: Vec::new(),
                excluded_columns: request.excluded_columns.clone(),
                excluded_ranges: request.excluded_ranges.clone(),
            };

            match execute_workbook_translation(
                &single_request,
                !request.skip_existing,
                job_context.clone(),
                |progress| {
                    on_progress(TranslateExcelFolderProgress {
                        phase: progress.phase,
                        file_index: scope.file_index,
                        total_files: scope.total_files,
                        current_file: scope.current_file.clone(),
                        file_completed: progress.completed,
                        file_total: progress.total,
                        translated_files: scope.translated_files,
                        skipped_files: scope.skipped_files,
                        failed_files: scope.failed_files,
                        translated_cells: scope.translated_cells + progress.translated,
                        failed_cells: scope.failed_cells + progress.failed,
                    });
                },
            )
            .await
            {
                Ok(res) => {
                    translated_files += 1;
                    translated_cells += res.translated;
                    skipped_cells += res.skipped;
                    failed_cells += res.failed;
                    for err in &res.errors {
                        errors.push(format!("{}: {err}", entry.relative_path));
                    }
                    files.push(FolderFileResult {
                        relative_path: entry.relative_path.clone(),
                        input_path: entry.input_path.clone(),
                        output_path: res.output_path,
                        status: "translated",
                        translated: res.translated,
                        skipped: res.skipped,
                        failed: res.failed,
                        error: None,
                    });
                }
                Err(error) => {
                    if is_cancelled(&request.task_id)? {
                        return Err(error);
                    }
                    failed_files += 1;
                    errors.push(format!("{}: {error}", entry.relative_path));
                    files.push(FolderFileResult {
                        relative_path: entry.relative_path.clone(),
                        input_path: entry.input_path.clone(),
                        output_path: entry.output_path.clone(),
                        status: "failed",
                        translated: 0,
                        skipped: 0,
                        failed: 0,
                        error: Some(error),
                    });
                }
            }
        }
        Ok(())
    }
    .await;

    clear_cancelled(&request.task_id);
    outcome?;

    on_progress(TranslateExcelFolderProgress {
        phase: "complete",
        file_index: total_files,
        total_files,
        current_file: String::new(),
        file_completed: 1,
        file_total: 1,
        translated_files,
        skipped_files,
        failed_files,
        translated_cells,
        failed_cells,
    });

    Ok(TranslateExcelFolderResult {
        output_dir: output_root.to_string_lossy().into_owned(),
        total_files,
        translated_files,
        skipped_files,
        failed_files,
        translated_cells,
        skipped_cells,
        failed_cells,
        errors,
        files,
    })
}

async fn execute_workbook_translation<F>(
    request: &TranslateExcelRequest,
    overwrite_output: bool,
    job_context: TranslationJobContext,
    mut on_progress: F,
) -> Result<TranslateExcelResult, String>
where
    F: FnMut(TranslateExcelProgress),
{
    let input = PathBuf::from(&request.input_path);
    let output = PathBuf::from(&request.output_path);
    validate_paths_with_overwrite(&input, &output, overwrite_output)?;

    let book = umya_spreadsheet::reader::xlsx::read(&input)
        .map_err(|error| format!("Unable to read Excel file: {error}"))?;
    let mut targets = Vec::new();
    let mut scanned = 0usize;
    let mut skipped = 0usize;
    let excluded_columns: HashSet<u32> = request
        .excluded_columns
        .iter()
        .filter_map(|value| parse_column(value))
        .collect();
    let excluded_ranges = request
        .excluded_ranges
        .iter()
        .map(|value| {
            parse_range(value).ok_or_else(|| {
                format!("Invalid excluded range '{value}'. Use A1:D20 or Sheet1!A1:D20.")
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    for sheet in book.sheet_collection() {
        if request
            .excluded_sheets
            .iter()
            .any(|name| name == sheet.name())
        {
            continue;
        }
        for cell in sheet.cells_sorted() {
            scanned += 1;
            if excluded_columns.contains(&cell.coordinate().col_num()) {
                skipped += 1;
                continue;
            }
            if excluded_ranges.iter().any(|range| {
                range.contains(
                    sheet.name(),
                    cell.coordinate().col_num(),
                    cell.coordinate().row_num(),
                )
            }) {
                skipped += 1;
                continue;
            }
            let value = cell.value().into_owned();
            if !eligible(
                cell,
                &value,
                request.skip_formulas,
                request.skip_product_codes,
            ) {
                skipped += 1;
                continue;
            }
            targets.push(CellTarget {
                sheet_name: sheet.name().to_string(),
                coordinate: cell.coordinate().to_string(),
                source: value,
            });
        }
    }
    drop(book);

    let connections = &job_context.connections;
    let mut unique = Vec::<String>::new();
    let mut positions = HashMap::<String, usize>::new();
    for target in &targets {
        if !positions.contains_key(&target.source) {
            positions.insert(target.source.clone(), unique.len());
            unique.push(target.source.clone());
        }
    }
    let checkpoint_path = translation_checkpoint_path(&output);
    let checkpoint_signature = translation_checkpoint_signature(request, &input)?;
    let mut checkpoint = load_translation_checkpoint(&checkpoint_path, &checkpoint_signature)?;
    let concurrency = connections
        .first()
        .map(|provider| provider.concurrency)
        .unwrap_or(1)
        .clamp(1, 32);
    let primary_uses_prompt_batch = connections.first().is_some_and(|provider| {
        matches!(
            provider.id.as_str(),
            "gemini" | "openai" | "claude" | "local" | "agent_cli" | "m365_copilot"
        )
    });
    let job_size = match connections.first().map(|provider| provider.id.as_str()) {
        Some("google") => GOOGLE_JOB_ITEMS,
        Some("gemini" | "openai" | "claude" | "local" | "agent_cli" | "m365_copilot") => {
            AI_JOB_ITEMS
        }
        _ => 1,
    };
    let job_character_limit = if primary_uses_prompt_batch {
        AI_JOB_CHARACTERS
    } else {
        usize::MAX
    };
    let mut translations = vec![None; unique.len()];
    let mut unique_errors = vec![None; unique.len()];
    for (index, text) in unique.iter().enumerate() {
        if let Some(value) = checkpoint.translations.get(text) {
            translations[index] = Some(value.clone());
        }
    }
    let mut successful_unique = translations.iter().filter(|value| value.is_some()).count();
    let mut completed_unique = successful_unique;
    let mut emit_step =
        |phase: &'static str, completed: usize, total: usize, translated: usize, failed: usize| {
            on_progress(TranslateExcelProgress {
                phase,
                completed,
                total,
                translated,
                skipped,
                failed,
            });
        };

    emit_step(
        if successful_unique > 0 {
            "resuming"
        } else {
            "translating"
        },
        completed_unique,
        unique.len(),
        successful_unique,
        0,
    );
    let pending_indices = translations
        .iter()
        .enumerate()
        .filter_map(|(index, value)| value.is_none().then_some(index))
        .collect::<Vec<_>>();
    let mut next_pending = 0usize;
    let mut jobs = tokio::task::JoinSet::new();
    while next_pending < pending_indices.len() && jobs.len() < concurrency {
        let end = translation_job_end(
            &pending_indices,
            next_pending,
            job_size,
            job_character_limit,
            &unique,
        );
        spawn_translation_job(
            &mut jobs,
            pending_indices[next_pending..end]
                .iter()
                .map(|&index| (index, unique[index].clone()))
                .collect(),
            job_context.clone(),
        );
        next_pending = end;
    }
    while let Some(completed) = jobs.join_next().await {
        if is_cancelled(&request.task_id)? {
            jobs.abort_all();
            return Err(format!(
                "Translation cancelled. Run Resume to continue from checkpoint: {}",
                checkpoint_path.display()
            ));
        }
        let completed = completed.map_err(|error| format!("Translation worker failed: {error}"))?;
        let mut stop_error = None;
        for (index, result) in completed {
            match result {
                Ok(value) => {
                    checkpoint
                        .translations
                        .insert(unique[index].clone(), value.translated.clone());
                    translations[index] = Some(value.translated);
                    successful_unique += 1;
                }
                Err(error) => {
                    unique_errors[index] = Some(error.clone());
                    stop_error.get_or_insert(error);
                }
            }
            completed_unique += 1;
        }
        save_translation_checkpoint(&checkpoint_path, &checkpoint)?;
        emit_step(
            "translating",
            completed_unique,
            unique.len(),
            successful_unique,
            unique_errors.iter().filter(|error| error.is_some()).count(),
        );
        if let Some(error) = stop_error {
            jobs.abort_all();
            return Err(format!(
                "API translation stopped early after retries and fallbacks failed: {error}. Run Resume to continue from checkpoint: {}",
                checkpoint_path.display()
            ));
        }
        if next_pending < pending_indices.len() {
            let end = translation_job_end(
                &pending_indices,
                next_pending,
                job_size,
                job_character_limit,
                &unique,
            );
            spawn_translation_job(
                &mut jobs,
                pending_indices[next_pending..end]
                    .iter()
                    .map(|&index| (index, unique[index].clone()))
                    .collect(),
                job_context.clone(),
            );
            next_pending = end;
        }
    }

    let mut translated_cells = 0usize;
    let mut failed_cells = 0usize;
    let mut errors = Vec::new();
    let mut cell_translations = Vec::new();
    for target in &targets {
        let index = positions[&target.source];
        if let Some(value) = &translations[index] {
            cell_translations.push(crate::engine::xlsx_patcher::CellTranslation {
                sheet_name: &target.sheet_name,
                coordinate: &target.coordinate,
                translated: value,
            });
            translated_cells += 1;
        } else {
            failed_cells += 1;
            let reason = unique_errors[index]
                .as_deref()
                .unwrap_or("Unknown translation error");
            errors.push(format!(
                "{}!{}: {}",
                target.sheet_name, target.coordinate, reason
            ));
        }
    }
    if is_cancelled(&request.task_id)? {
        return Err(format!(
            "Translation cancelled. Run Resume to continue from checkpoint: {}",
            checkpoint_path.display()
        ));
    }
    let temp = temporary_output(&output);
    emit_step(
        "writing",
        unique.len(),
        unique.len(),
        translated_cells,
        failed_cells,
    );
    crate::engine::xlsx_patcher::write_translated_xlsx(&input, &temp, &cell_translations)
        .map_err(|error| format!("Unable to write translated workbook: {error}"))?;
    if overwrite_output && output.exists() {
        std::fs::remove_file(&output)
            .map_err(|error| format!("Unable to replace existing output file: {error}"))?;
    }
    std::fs::rename(&temp, &output)
        .map_err(|error| format!("Unable to finalize output file: {error}"))?;
    let log_path = translation_log_path(&output);
    write_translation_log(
        &log_path,
        request,
        scanned,
        translated_cells,
        skipped,
        failed_cells,
        &errors,
    )?;
    if checkpoint_path.exists() {
        std::fs::remove_file(&checkpoint_path)
            .map_err(|error| format!("Unable to remove completed checkpoint: {error}"))?;
    }
    emit_step(
        "complete",
        unique.len(),
        unique.len(),
        translated_cells,
        failed_cells,
    );
    Ok(TranslateExcelResult {
        output_path: output.to_string_lossy().into_owned(),
        scanned,
        translated: translated_cells,
        skipped,
        unique_texts: unique.len(),
        failed: failed_cells,
        errors,
        log_path: log_path.to_string_lossy().into_owned(),
    })
}

fn translation_job_end(
    pending_indices: &[usize],
    start: usize,
    max_items: usize,
    max_characters: usize,
    texts: &[String],
) -> usize {
    let maximum_end = (start + max_items.max(1)).min(pending_indices.len());
    let mut end = start;
    let mut characters = 0usize;
    while end < maximum_end {
        let next_characters = texts[pending_indices[end]].chars().count();
        if end > start && characters.saturating_add(next_characters) > max_characters {
            break;
        }
        characters = characters.saturating_add(next_characters);
        end += 1;
    }
    end.max(start + 1).min(pending_indices.len())
}

fn translation_checkpoint_path(output: &Path) -> PathBuf {
    let file_name = output
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("translated.xlsx");
    output.with_file_name(format!("{file_name}.translation-resume.json"))
}

fn translation_checkpoint_signature(
    request: &TranslateExcelRequest,
    input: &Path,
) -> Result<String, String> {
    let metadata = std::fs::metadata(input)
        .map_err(|error| format!("Unable to inspect input file: {error}"))?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|value| value.as_secs());
    serde_json::to_string(&serde_json::json!({
        "inputPath": request.input_path,
        "inputLength": metadata.len(),
        "inputModified": modified,
        "sourceLang": request.source_lang,
        "targetLang": request.target_lang,
        "engine": request.engine,
        "skipFormulas": request.skip_formulas,
        "skipProductCodes": request.skip_product_codes,
        "excludedSheets": request.excluded_sheets,
        "excludedColumns": request.excluded_columns,
        "excludedRanges": request.excluded_ranges,
    }))
    .map_err(|error| error.to_string())
}

fn load_translation_checkpoint(
    path: &Path,
    signature: &str,
) -> Result<TranslationCheckpoint, String> {
    if !path.exists() {
        return Ok(TranslationCheckpoint {
            version: CHECKPOINT_VERSION,
            signature: signature.into(),
            translations: HashMap::new(),
        });
    }
    let serialized = std::fs::read_to_string(path)
        .map_err(|error| format!("Unable to read translation checkpoint: {error}"))?;
    let checkpoint: TranslationCheckpoint = serde_json::from_str(&serialized)
        .map_err(|error| format!("Invalid translation checkpoint: {error}"))?;
    if checkpoint.version != CHECKPOINT_VERSION || checkpoint.signature != signature {
        return Ok(TranslationCheckpoint {
            version: CHECKPOINT_VERSION,
            signature: signature.into(),
            translations: HashMap::new(),
        });
    }
    Ok(checkpoint)
}

fn save_translation_checkpoint(
    path: &Path,
    checkpoint: &TranslationCheckpoint,
) -> Result<(), String> {
    let serialized =
        serde_json::to_vec(checkpoint).map_err(|error| format!("Checkpoint error: {error}"))?;
    let temp = path.with_extension("resume.tmp");
    std::fs::write(&temp, serialized)
        .map_err(|error| format!("Unable to write translation checkpoint: {error}"))?;
    if path.exists() {
        std::fs::remove_file(path)
            .map_err(|error| format!("Unable to replace translation checkpoint: {error}"))?;
    }
    std::fs::rename(&temp, path)
        .map_err(|error| format!("Unable to finalize translation checkpoint: {error}"))
}

fn spawn_translation_job(
    jobs: &mut tokio::task::JoinSet<
        Vec<(
            usize,
            Result<crate::engine::translator::TranslateResult, String>,
        )>,
    >,
    work: Vec<(usize, String)>,
    context: TranslationJobContext,
) {
    jobs.spawn(async move {
        let TranslationJobContext {
            source_lang,
            target_lang,
            connections,
            strategy,
            policy,
        } = context;
        let (indices, texts): (Vec<_>, Vec<_>) = work.into_iter().unzip();
        match crate::engine::translation_manager::translate_many_with_fallback(
            &texts,
            &source_lang,
            &target_lang,
            connections,
            strategy,
            policy,
        )
        .await
        {
            Ok(results) => indices.into_iter().zip(results).collect(),
            Err(error) => indices
                .into_iter()
                .map(|index| (index, Err(error.clone())))
                .collect(),
        }
    });
}

#[tauri::command]
pub fn open_excel_output_location(path: String) -> Result<(), String> {
    let output = PathBuf::from(path);
    if !output.exists() {
        return Err("The output file no longer exists".into());
    }
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = std::process::Command::new("explorer.exe");
        if output.is_dir() {
            command.arg(&output);
        } else {
            command.arg("/select,").arg(&output);
        }
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        if output.is_dir() {
            command.arg(&output);
        } else {
            command.arg("-R").arg(&output);
        }
        command
    };
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        if output.is_dir() {
            command.arg(&output);
        } else {
            command.arg(output.parent().unwrap_or(Path::new(".")));
        }
        command
    };
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Unable to open output location: {error}"))
}

#[tauri::command]
pub fn open_file_with(path: String) -> Result<(), String> {
    let path = PathBuf::from(path);
    if !path.exists() {
        return Err("The file no longer exists".into());
    }
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = std::process::Command::new("rundll32.exe");
        command.arg("shell32.dll,OpenAs_RunDLL").arg(&path);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(&path);
        command
    };
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(&path);
        command
    };
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Unable to open file: {error}"))
}

#[tauri::command]
pub fn open_file_terminal(path: String) -> Result<(), String> {
    let path = PathBuf::from(path);
    let directory = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(Path::new(".")).to_path_buf()
    };
    if !directory.exists() {
        return Err("The file directory no longer exists".into());
    }
    #[cfg(target_os = "windows")]
    {
        let wt_result = std::process::Command::new("wt.exe")
            .args(["-d"])
            .arg(&directory)
            .spawn();
        if wt_result.is_ok() {
            return Ok(());
        }
        std::process::Command::new("cmd.exe")
            .args(["/K", "cd", "/D"])
            .arg(&directory)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("Unable to open terminal: {error}"))
    }
    #[cfg(target_os = "macos")]
    return std::process::Command::new("open")
        .args(["-a", "Terminal"])
        .arg(&directory)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Unable to open terminal: {error}"));
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    return std::process::Command::new(
        std::env::var("TERMINAL").unwrap_or_else(|_| "x-terminal-emulator".into()),
    )
    .current_dir(&directory)
    .spawn()
    .map(|_| ())
    .map_err(|error| format!("Unable to open terminal: {error}"));
}

fn is_cancelled(task_id: &str) -> Result<bool, String> {
    Ok(CANCELLED
        .get_or_init(Default::default)
        .lock()
        .map_err(|e| e.to_string())?
        .contains(task_id))
}
fn clear_cancelled(task_id: &str) {
    if let Ok(mut values) = CANCELLED.get_or_init(Default::default).lock() {
        values.remove(task_id);
    }
}

fn eligible(
    cell: &umya_spreadsheet::Cell,
    value: &str,
    skip_formulas: bool,
    skip_codes: bool,
) -> bool {
    let value = value.trim();
    if value.is_empty() || cell.value_number().is_some() || (skip_formulas && cell.is_formula()) {
        return false;
    }
    !(skip_codes && looks_like_product_code(value))
}

fn looks_like_product_code(value: &str) -> bool {
    value.len() >= 3
        && value.bytes().any(|byte| byte.is_ascii_digit())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'/' | b'.'))
}

fn parse_column(value: &str) -> Option<u32> {
    let mut result = 0u32;
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    for byte in value.bytes() {
        let upper = byte.to_ascii_uppercase();
        if !upper.is_ascii_uppercase() {
            return None;
        }
        result = result
            .checked_mul(26)?
            .checked_add((upper - b'A' + 1) as u32)?;
    }
    Some(result)
}

fn parse_cell_reference(value: &str) -> Option<(Option<u32>, Option<u32>)> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let letters = value
        .bytes()
        .take_while(|byte| byte.is_ascii_alphabetic())
        .count();
    let (column, row) = value.split_at(letters);
    if row.bytes().any(|byte| !byte.is_ascii_digit()) {
        return None;
    }
    let column = (!column.is_empty()).then(|| parse_column(column)).flatten();
    let row = if row.is_empty() {
        None
    } else {
        row.parse::<u32>().ok().filter(|row| *row > 0)
    };
    (column.is_some() || row.is_some()).then_some((column, row))
}

fn parse_range(value: &str) -> Option<CellRange> {
    let value = value.trim();
    let (sheet, cells) = match value.rsplit_once('!') {
        Some((sheet, cells)) => (
            Some(sheet.trim().trim_matches('\'').to_string()),
            cells.trim(),
        ),
        None => (None, value),
    };
    if sheet.as_ref().is_some_and(|sheet| sheet.is_empty()) {
        return None;
    }
    let (start, end) = cells.split_once(':').unwrap_or((cells, cells));
    let (start_col, start_row) = parse_cell_reference(start)?;
    let (end_col, end_row) = parse_cell_reference(end)?;
    if start_col.is_some() != end_col.is_some() || start_row.is_some() != end_row.is_some() {
        return None;
    }
    let (start_col, end_col) = match (start_col, end_col) {
        (Some(start), Some(end)) => (start.min(end), start.max(end)),
        (None, None) => (1, u32::MAX),
        _ => return None,
    };
    let (start_row, end_row) = match (start_row, end_row) {
        (Some(start), Some(end)) => (start.min(end), start.max(end)),
        (None, None) => (1, u32::MAX),
        _ => return None,
    };
    Some(CellRange {
        sheet,
        start_col,
        end_col,
        start_row,
        end_row,
    })
}

fn paths_refer_to_same_location(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn validate_paths_with_overwrite(
    input: &Path,
    output: &Path,
    allow_overwrite: bool,
) -> Result<(), String> {
    if !input.is_file() {
        return Err("Input Excel file does not exist".into());
    }
    if input
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| !value.eq_ignore_ascii_case("xlsx"))
        .unwrap_or(true)
    {
        return Err("Only .xlsx files are supported".into());
    }
    if paths_refer_to_same_location(input, output) {
        return Err("Output must be different from the input file".into());
    }
    if output.exists() && !allow_overwrite {
        return Err("Output file already exists".into());
    }
    let parent = output
        .parent()
        .ok_or("Output path has no parent directory")?;
    if !parent.is_dir() {
        return Err("Output directory does not exist".into());
    }
    Ok(())
}

fn is_ignored_dir_name(name: &str) -> bool {
    matches!(name, ".git" | "node_modules" | "target")
}

fn is_source_excel_candidate(path: &Path, same_folder: bool, target_lang: &str) -> bool {
    let Some(ext) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    if !ext.eq_ignore_ascii_case("xlsx") {
        return false;
    }
    let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    if file_name.starts_with("~$") || file_name.starts_with(".sbt-translate-") {
        return false;
    }
    if same_folder {
        let lang_suffix = format!("_{}", target_lang.trim().to_ascii_lowercase());
        if let Some(stem) = path.file_stem().and_then(|value| value.to_str()) {
            if !target_lang.trim().is_empty() && stem.to_ascii_lowercase().ends_with(&lang_suffix) {
                return false;
            }
        }
    }
    true
}

fn collect_folder_workbooks(
    input_root: &Path,
    output_root: &Path,
    target_lang: &str,
    recursive: bool,
) -> Result<(bool, Vec<ExcelFolderEntry>), String> {
    if !input_root.is_dir() {
        return Err("Input folder does not exist".into());
    }
    let canon_in = std::fs::canonicalize(input_root).unwrap_or_else(|_| input_root.to_path_buf());
    let canon_out =
        std::fs::canonicalize(output_root).unwrap_or_else(|_| output_root.to_path_buf());
    let same_folder = canon_in == canon_out;
    let skip_output_subtree = !same_folder && canon_out.starts_with(&canon_in);
    let target_suffix = if target_lang.trim().is_empty() {
        "translated".to_string()
    } else {
        target_lang.trim().to_string()
    };

    let mut stack = vec![input_root.to_path_buf()];
    let mut entries = Vec::new();

    while let Some(dir) = stack.pop() {
        let read_dir = std::fs::read_dir(&dir)
            .map_err(|error| format!("Unable to scan folder '{}': {error}", dir.display()))?;
        for item in read_dir {
            let item = item.map_err(|error| format!("Unable to read directory entry: {error}"))?;
            let path = item.path();
            if path.is_dir() {
                if !recursive {
                    continue;
                }
                if let Some(name) = path.file_name().and_then(|value| value.to_str()) {
                    if is_ignored_dir_name(name) {
                        continue;
                    }
                }
                if skip_output_subtree {
                    let canon_child = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                    if canon_child == canon_out {
                        continue;
                    }
                }
                stack.push(path);
                continue;
            }
            if !path.is_file() || !is_source_excel_candidate(&path, same_folder, &target_suffix) {
                continue;
            }
            let relative = path.strip_prefix(input_root).unwrap_or(&path).to_path_buf();
            let output_path = if same_folder {
                let stem = path
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .unwrap_or("workbook");
                path.with_file_name(format!("{stem}_{target_suffix}.xlsx"))
            } else {
                output_root.join(&relative)
            };
            entries.push(ExcelFolderEntry {
                input_path: path.to_string_lossy().into_owned(),
                output_path: output_path.to_string_lossy().into_owned(),
                relative_path: relative.to_string_lossy().replace('\\', "/"),
            });
        }
    }

    entries.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok((same_folder, entries))
}

fn temporary_output(output: &Path) -> PathBuf {
    let stamp = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
    output.with_file_name(format!(".sbt-translate-{stamp}.tmp.xlsx"))
}

fn translation_log_path(output: &Path) -> PathBuf {
    output.with_extension("translation.log")
}

fn write_translation_log(
    path: &Path,
    request: &TranslateExcelRequest,
    scanned: usize,
    translated: usize,
    skipped: usize,
    failed: usize,
    errors: &[String],
) -> Result<(), String> {
    let mut lines = vec![
        format!("Timestamp: {}", chrono::Utc::now().to_rfc3339()),
        format!("Input: {}", request.input_path),
        format!("Output: {}", request.output_path),
        format!("Engine: {}", request.engine),
        format!("Languages: {} -> {}", request.source_lang, request.target_lang),
        format!(
            "Summary: {scanned} scanned, {translated} translated, {skipped} skipped, {failed} failed"
        ),
    ];
    if !errors.is_empty() {
        lines.push(String::new());
        lines.push("Cell errors:".into());
        lines.extend(errors.iter().cloned());
    }
    std::fs::write(path, lines.join("\r\n"))
        .map_err(|error| format!("Unable to write translation log: {error}"))
}

fn emit_progress_payload(app: &AppHandle, progress: TranslateExcelProgress) {
    let _ = app.emit("translation-file-progress", progress);
}

fn emit_folder_progress(app: &AppHandle, progress: TranslateExcelFolderProgress) {
    let _ = app.emit("translation-folder-progress", progress);
}

#[cfg(test)]
mod tests {
    use super::{
        collect_folder_workbooks, load_translation_checkpoint, looks_like_product_code,
        parse_column, parse_range, save_translation_checkpoint, translation_job_end,
        validate_paths_with_overwrite, CellRange, TranslationCheckpoint, CHECKPOINT_VERSION,
    };
    use std::collections::HashMap;

    #[test]
    fn detects_product_codes_without_skipping_normal_text() {
        assert!(looks_like_product_code("AB-1234"));
        assert!(!looks_like_product_code("注文番号123"));
        assert!(!looks_like_product_code("保存"));
    }

    #[test]
    fn parses_excel_columns() {
        assert_eq!(parse_column("A"), Some(1));
        assert_eq!(parse_column("AA"), Some(27));
        assert_eq!(parse_column("2"), None);
    }

    #[test]
    fn parses_excel_ranges() {
        assert_eq!(
            parse_range("Sheet 1!A1:D20"),
            Some(CellRange {
                sheet: Some("Sheet 1".into()),
                start_col: 1,
                end_col: 4,
                start_row: 1,
                end_row: 20,
            })
        );
        assert_eq!(parse_range("C:C").unwrap().start_col, 3);
        assert_eq!(parse_range("2:5").unwrap().end_row, 5);
        assert!(parse_range("A1:5").is_none());
    }

    #[test]
    fn prompt_jobs_respect_item_and_character_limits() {
        let texts = vec!["12345".into(), "67890".into(), "abc".into()];
        let pending = vec![0, 1, 2];
        assert_eq!(translation_job_end(&pending, 0, 20, 8, &texts), 1);
        assert_eq!(translation_job_end(&pending, 0, 2, 20, &texts), 2);
        assert_eq!(translation_job_end(&pending, 2, 20, 1, &texts), 3);
    }

    #[test]
    fn checkpoint_round_trip_supports_resume() {
        let path = std::env::temp_dir().join(format!(
            "sbt-translation-checkpoint-{}-{}.json",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let checkpoint = TranslationCheckpoint {
            version: CHECKPOINT_VERSION,
            signature: "same-workbook-and-settings".into(),
            translations: HashMap::from([("保存".into(), "Lưu".into())]),
        };
        save_translation_checkpoint(&path, &checkpoint).expect("save checkpoint");
        let restored = load_translation_checkpoint(&path, "same-workbook-and-settings")
            .expect("load checkpoint");
        assert_eq!(restored.translations.get("保存"), Some(&"Lưu".to_string()));
        std::fs::remove_file(&path).expect("remove test checkpoint");
    }

    #[test]
    fn collects_folder_workbooks_for_same_and_separate_output_dirs() {
        let base = std::env::temp_dir().join(format!(
            "sbt-folder-scan-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let nested = base.join("2026");
        let out_sub = base.join("translated");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&out_sub).unwrap();
        std::fs::write(base.join("a.xlsx"), b"x").unwrap();
        std::fs::write(base.join("a_vi.xlsx"), b"x").unwrap();
        std::fs::write(base.join("~$a.xlsx"), b"x").unwrap();
        std::fs::write(base.join(".sbt-translate-1.tmp.xlsx"), b"x").unwrap();
        std::fs::write(nested.join("b.xlsx"), b"x").unwrap();
        std::fs::write(out_sub.join("ignored.xlsx"), b"x").unwrap();
        std::fs::write(base.join("readme.txt"), b"x").unwrap();

        let (same, entries) = collect_folder_workbooks(&base, &base, "vi", true).unwrap();
        assert!(same);
        let rels: Vec<_> = entries.iter().map(|e| e.relative_path.as_str()).collect();
        assert_eq!(
            rels,
            vec!["2026/b.xlsx", "a.xlsx", "translated/ignored.xlsx"]
        );
        assert!(entries[1].output_path.ends_with("a_vi.xlsx"));

        let (same_sep, entries_sep) =
            collect_folder_workbooks(&base, &out_sub, "vi", true).unwrap();
        assert!(!same_sep);
        let rels_sep: Vec<_> = entries_sep
            .iter()
            .map(|e| e.relative_path.as_str())
            .collect();
        assert_eq!(rels_sep, vec!["2026/b.xlsx", "a.xlsx", "a_vi.xlsx"]);
        assert!(entries_sep[0]
            .output_path
            .replace('\\', "/")
            .ends_with("translated/2026/b.xlsx"));

        let (_same_flat, entries_flat) =
            collect_folder_workbooks(&base, &base, "vi", false).unwrap();
        assert_eq!(entries_flat.len(), 1);
        assert_eq!(entries_flat[0].relative_path, "a.xlsx");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn validate_paths_respects_overwrite_flag_and_blocks_source() {
        let base = std::env::temp_dir().join(format!(
            "sbt-validate-paths-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let src = base.join("src.xlsx");
        let dst = base.join("dst.xlsx");
        std::fs::write(&src, b"x").unwrap();
        std::fs::write(&dst, b"y").unwrap();

        assert!(validate_paths_with_overwrite(&src, &src, true).is_err());
        assert!(validate_paths_with_overwrite(&src, &dst, false).is_err());
        assert!(validate_paths_with_overwrite(&src, &dst, true).is_ok());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn translates_folder_of_styled_workbooks_end_to_end() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
            time::Duration,
        };

        let base = std::env::temp_dir().join(format!(
            "sbt-folder-e2e-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let sub_in = base.join("sub");
        let separate_out = std::env::temp_dir().join(format!(
            "sbt-folder-e2e-out-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&sub_in).unwrap();

        let create_styled_book = |path: &std::path::Path, text: &str| {
            let mut book = umya_spreadsheet::new_file();
            let sheet = book.sheet_mut(0).unwrap();
            sheet.cell_mut("A1").set_value(text);
            sheet
                .cell_mut("A1")
                .style_mut()
                .set_background_color(umya_spreadsheet::Color::COLOR_DARKBLUE_STR);
            sheet.cell_mut("B1").set_value("AB-1234");
            sheet.cell_mut("C1").set_formula("1+1");
            sheet.cell_mut("D1").set_value("除外");
            umya_spreadsheet::writer::xlsx::write(&book, path).expect("write test workbook");
        };

        let file1 = base.join("report.xlsx");
        let file2 = sub_in.join("nested.xlsx");
        create_styled_book(&file1, "保存");
        create_styled_book(&file2, "取消");
        std::fs::write(base.join("~$report.xlsx"), b"lock").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock openai");
        let address = listener.local_addr().expect("mock addr");
        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().expect("accept request");
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .expect("read timeout");
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let read = stream.read(&mut buf).expect("read http");
                    if read == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..read]);
                    let Some(end) = req.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let headers = String::from_utf8_lossy(&req[..end]);
                    let len = headers
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if req.len() >= end + 4 + len {
                        break;
                    }
                }
                let text_req = String::from_utf8_lossy(&req);
                let translated = if text_req.contains("保存") {
                    "Lưu"
                } else if text_req.contains("取消") {
                    "Hủy"
                } else {
                    "OK"
                };
                let body = serde_json::json!({
                    "choices": [{"message": {"content": translated}}]
                })
                .to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .expect("write response");
            }
        });

        let provider = super::providers::ProviderConnection {
            id: "local".into(),
            name: "Mock Local".into(),
            model: "mock".into(),
            base_url: format!("http://{address}/v1"),
            api_key: None,
            timeout_seconds: 5,
            retries: 0,
            concurrency: 1,
        };
        let context = super::TranslationJobContext {
            source_lang: "ja".into(),
            target_lang: "vi".into(),
            connections: vec![provider],
            strategy: 0,
            policy: super::providers::TranslationPolicy {
                use_dictionary: false,
                use_translation_memory: false,
                use_cache: false,
                save_translation_memory: false,
                cache_ttl_seconds: 60,
            },
        };

        // Pass 1: Same-folder mode writes report_vi.xlsx and sub/nested_vi.xlsx.
        let req_same = super::TranslateExcelFolderRequest {
            task_id: "folder-e2e-1".into(),
            input_dir: base.to_string_lossy().into_owned(),
            output_dir: base.to_string_lossy().into_owned(),
            source_lang: "ja".into(),
            target_lang: "vi".into(),
            engine: "Mock Local".into(),
            skip_formulas: true,
            skip_product_codes: true,
            excluded_columns: vec!["D".into()],
            excluded_ranges: vec![],
            recursive: true,
            skip_existing: true,
        };
        let mut phases = Vec::new();
        let res1 = super::execute_folder_translation(&req_same, context.clone(), |p| {
            phases.push(p.phase);
        })
        .await
        .expect("same-folder translation");
        assert_eq!(res1.total_files, 2);
        assert_eq!(res1.translated_files, 2);
        assert_eq!(res1.skipped_files, 0);
        assert_eq!(res1.failed_files, 0);
        assert_eq!(res1.translated_cells, 2);
        assert!(phases.contains(&"complete"));

        let out_same1 = umya_spreadsheet::reader::xlsx::read(base.join("report_vi.xlsx"))
            .expect("read report_vi.xlsx");
        let s1 = out_same1.sheet(0).unwrap();
        assert_eq!(s1.cell("A1").unwrap().value(), "Lưu");
        assert_eq!(s1.cell("B1").unwrap().value(), "AB-1234");
        assert!(s1.cell("C1").unwrap().is_formula());
        assert_eq!(s1.cell("D1").unwrap().value(), "除外");
        assert_eq!(
            s1.cell("A1")
                .unwrap()
                .style()
                .fill()
                .unwrap()
                .pattern_fill()
                .unwrap()
                .foreground_color()
                .unwrap()
                .argb_str(),
            umya_spreadsheet::Color::COLOR_DARKBLUE_STR
        );
        // Source file must remain unmodified.
        let src_after = umya_spreadsheet::reader::xlsx::read(&file1).expect("read original");
        assert_eq!(
            src_after.sheet(0).unwrap().cell("A1").unwrap().value(),
            "保存"
        );

        let out_same2 = umya_spreadsheet::reader::xlsx::read(sub_in.join("nested_vi.xlsx"))
            .expect("read nested_vi.xlsx");
        assert_eq!(
            out_same2.sheet(0).unwrap().cell("A1").unwrap().value(),
            "Hủy"
        );

        // Pass 2: Running again with skip_existing skips already-translated outputs and ignores *_vi.xlsx sources.
        let res2 = super::execute_folder_translation(&req_same, context.clone(), |_| {})
            .await
            .expect("same-folder skip existing");
        assert_eq!(res2.total_files, 2);
        assert_eq!(res2.translated_files, 0);
        assert_eq!(res2.skipped_files, 2);

        // Pass 3: Separate output folder mirrors filenames without _vi suffix when input has only sources.
        let _ = std::fs::remove_file(base.join("report_vi.xlsx"));
        let _ = std::fs::remove_file(base.join("report_vi.translation.log"));
        let _ = std::fs::remove_file(sub_in.join("nested_vi.xlsx"));
        let _ = std::fs::remove_file(sub_in.join("nested_vi.translation.log"));
        let req_sep = super::TranslateExcelFolderRequest {
            task_id: "folder-e2e-2".into(),
            input_dir: base.to_string_lossy().into_owned(),
            output_dir: separate_out.to_string_lossy().into_owned(),
            source_lang: "ja".into(),
            target_lang: "vi".into(),
            engine: "Mock Local".into(),
            skip_formulas: true,
            skip_product_codes: true,
            excluded_columns: vec!["D".into()],
            excluded_ranges: vec![],
            recursive: true,
            skip_existing: true,
        };
        let res3 = super::execute_folder_translation(&req_sep, context, |_| {})
            .await
            .expect("separate-folder translation");
        assert_eq!(res3.total_files, 2);
        assert_eq!(res3.translated_files, 2);
        let out_sep1 = umya_spreadsheet::reader::xlsx::read(separate_out.join("report.xlsx"))
            .expect("read separate report.xlsx");
        assert_eq!(
            out_sep1.sheet(0).unwrap().cell("A1").unwrap().value(),
            "Lưu"
        );
        let out_sep2 =
            umya_spreadsheet::reader::xlsx::read(separate_out.join("sub").join("nested.xlsx"))
                .expect("read separate sub/nested.xlsx");
        assert_eq!(
            out_sep2.sheet(0).unwrap().cell("A1").unwrap().value(),
            "Hủy"
        );

        server.join().expect("mock server join");
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&separate_out);
    }
}
