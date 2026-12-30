<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { open, save } from "@tauri-apps/plugin-dialog";
  import { onMount } from "svelte";

  type Mode = "file" | "folder";
  type Progress = { phase: string; completed: number; total: number; translated: number; skipped: number; failed: number };
  type Result = { outputPath: string; scanned: number; translated: number; skipped: number; uniqueTexts: number; failed: number; errors: string[]; logPath: string };
  type WorkbookInfo = { sheets: string[]; cells: number };
  type FolderEntry = { inputPath: string; outputPath: string; relativePath: string };
  type FolderInfo = { inputDir: string; outputDir: string; sameFolder: boolean; count: number; files: FolderEntry[] };
  type FolderProgress = {
    phase: string;
    fileIndex: number;
    totalFiles: number;
    currentFile: string;
    fileCompleted: number;
    fileTotal: number;
    translatedFiles: number;
    skippedFiles: number;
    failedFiles: number;
    translatedCells: number;
    failedCells: number;
  };
  type FolderFileResult = { relativePath: string; inputPath: string; outputPath: string; status: string; translated: number; skipped: number; failed: number; error: string | null };
  type FolderResult = {
    outputDir: string;
    totalFiles: number;
    translatedFiles: number;
    skippedFiles: number;
    failedFiles: number;
    translatedCells: number;
    skippedCells: number;
    failedCells: number;
    errors: string[];
    files: FolderFileResult[];
  };

  let { engines, defaultEngine, onclose }: { engines: string[]; defaultEngine: string; onclose: () => void } = $props();

  let mode = $state<Mode>("file");
  let inputPath = $state("");
  let outputPath = $state("");
  let inputDir = $state("");
  let outputDir = $state("");
  let recursive = $state(true);
  let skipExisting = $state(true);
  let folderInfo = $state<FolderInfo | null>(null);

  let engine = $state("Google Translate");
  let sourceLang = $state("ja");
  let targetLang = $state("vi");
  let skipFormulas = $state(true);
  let skipProductCodes = $state(true);
  let sheets = $state<string[]>([]);
  let excludedSheets = $state<string[]>([]);
  let excludedColumns = $state("");
  let excludedRanges = $state("");
  let workbookCells = $state(0);

  let running = $state(false);
  let progress = $state<Progress>({ phase: "ready", completed: 0, total: 0, translated: 0, skipped: 0, failed: 0 });
  let folderProgress = $state<FolderProgress>({
    phase: "ready",
    fileIndex: 0,
    totalFiles: 0,
    currentFile: "",
    fileCompleted: 0,
    fileTotal: 0,
    translatedFiles: 0,
    skippedFiles: 0,
    failedFiles: 0,
    translatedCells: 0,
    failedCells: 0,
  });
  let error = $state("");
  let result = $state<Result | null>(null);
  let folderResult = $state<FolderResult | null>(null);
  let taskId = $state("");
  let resumeAvailable = $state(false);

  onMount(() => { engine = defaultEngine; });

  function suggestedOutput(path: string) {
    const dot = path.toLowerCase().lastIndexOf(".xlsx");
    return dot >= 0 ? `${path.slice(0, dot)}_${targetLang}.xlsx` : `${path}_${targetLang}.xlsx`;
  }

  function outputFileLabel(entry: FolderEntry): string {
    const normalized = entry.outputPath.replace(/\\/g, "/");
    const root = (folderInfo?.outputDir || outputDir || inputDir).replace(/\\/g, "/").replace(/\/+$/, "");
    if (root && normalized.toLowerCase().startsWith(`${root.toLowerCase()}/`)) {
      return normalized.slice(root.length + 1);
    }
    return normalized.split("/").pop() || entry.relativePath;
  }

  async function detectResume() {
    try {
      resumeAvailable = Boolean(outputPath) && await invoke<boolean>("has_excel_translation_checkpoint", { outputPath });
    } catch {
      resumeAvailable = false;
    }
  }

  async function inspectFolder() {
    if (!inputDir) {
      folderInfo = null;
      return;
    }
    error = "";
    try {
      folderInfo = await invoke<FolderInfo>("inspect_excel_folder", {
        path: inputDir,
        outputDir: outputDir || inputDir,
        targetLang,
        recursive,
      });
    } catch (reason) {
      error = String(reason);
      folderInfo = null;
    }
  }

  async function chooseInput() {
    const selected = await open({ multiple: false, filters: [{ name: "Excel Workbook", extensions: ["xlsx"] }] });
    if (typeof selected !== "string") return;
    inputPath = selected;
    outputPath = suggestedOutput(selected);
    excludedSheets = [];
    result = null;
    error = "";
    resumeAvailable = false;
    try {
      const info = await invoke<WorkbookInfo>("inspect_excel_file", { path: selected });
      sheets = info.sheets;
      workbookCells = info.cells;
      await detectResume();
    } catch (reason) {
      error = String(reason);
      sheets = [];
    }
  }

  async function chooseOutput() {
    const selected = await save({ defaultPath: outputPath || undefined, filters: [{ name: "Excel Workbook", extensions: ["xlsx"] }] });
    if (selected) {
      outputPath = selected;
      await detectResume();
    }
  }

  async function chooseInputDir() {
    const selected = await open({ directory: true, multiple: false, defaultPath: inputDir || undefined, title: "Choose input folder" });
    if (typeof selected !== "string") return;
    const previousInput = inputDir;
    inputDir = selected;
    if (!outputDir || outputDir === previousInput) {
      outputDir = selected;
    }
    folderResult = null;
    await inspectFolder();
  }

  async function chooseOutputDir() {
    const selected = await open({ directory: true, multiple: false, defaultPath: outputDir || inputDir || undefined, title: "Choose output folder" });
    if (typeof selected !== "string") return;
    outputDir = selected;
    folderResult = null;
    await inspectFolder();
  }

  function useSameOutputDir() {
    if (!inputDir) return;
    outputDir = inputDir;
    folderResult = null;
    void inspectFolder();
  }

  function swap() {
    const next = sourceLang;
    sourceLang = targetLang;
    targetLang = next;
    if (inputPath) outputPath = suggestedOutput(inputPath);
    if (mode === "folder" && inputDir) void inspectFolder();
  }

  function toggleSheet(sheet: string, excluded: boolean) {
    excludedSheets = excluded ? [...excludedSheets, sheet] : excludedSheets.filter(item => item !== sheet);
  }

  async function start() {
    const parsedCols = excludedColumns.split(",").map(v => v.trim()).filter(Boolean);
    const parsedRanges = excludedRanges.split(",").map(v => v.trim()).filter(Boolean);

    if (mode === "file") {
      if (!inputPath || !outputPath) {
        error = "Select both input and output files.";
        return;
      }
      running = true;
      error = "";
      result = null;
      taskId = `${Date.now()}-${Math.random().toString(36).slice(2)}`;
      const unlisten = await listen<Progress>("translation-file-progress", event => progress = event.payload);
      try {
        result = await invoke<Result>("translate_excel_file", {
          request: {
            taskId,
            inputPath,
            outputPath,
            sourceLang,
            targetLang,
            engine,
            skipFormulas,
            skipProductCodes,
            excludedSheets,
            excludedColumns: parsedCols,
            excludedRanges: parsedRanges,
          },
        });
        resumeAvailable = false;
      } catch (reason) {
        error = String(reason);
        resumeAvailable = error.includes("Resume") || error.includes("checkpoint");
      } finally {
        unlisten();
        running = false;
      }
      return;
    }

    if (!inputDir) {
      error = "Select an input folder.";
      return;
    }
    const targetDir = outputDir || inputDir;
    running = true;
    error = "";
    folderResult = null;
    folderProgress = {
      phase: "scanning",
      fileIndex: 0,
      totalFiles: folderInfo?.count ?? 0,
      currentFile: "",
      fileCompleted: 0,
      fileTotal: 0,
      translatedFiles: 0,
      skippedFiles: 0,
      failedFiles: 0,
      translatedCells: 0,
      failedCells: 0,
    };
    taskId = `${Date.now()}-${Math.random().toString(36).slice(2)}`;
    const unlisten = await listen<FolderProgress>("translation-folder-progress", event => folderProgress = event.payload);
    try {
      folderResult = await invoke<FolderResult>("translate_excel_folder", {
        request: {
          taskId,
          inputDir,
          outputDir: targetDir,
          sourceLang,
          targetLang,
          engine,
          skipFormulas,
          skipProductCodes,
          excludedColumns: parsedCols,
          excludedRanges: parsedRanges,
          recursive,
          skipExisting,
        },
      });
    } catch (reason) {
      error = String(reason);
    } finally {
      unlisten();
      running = false;
      await inspectFolder();
    }
  }

  async function cancel() {
    if (taskId) await invoke("cancel_excel_translation", { taskId });
  }

  async function openOutput() {
    if (result) await invoke("open_excel_output_location", { path: result.outputPath });
  }

  async function openFolderOutput() {
    if (folderResult) await invoke("open_excel_output_location", { path: folderResult.outputDir });
  }
</script>

<div class="overlay" role="presentation"><div class="dialog" role="dialog" aria-modal="true" aria-labelledby="file-trans-title" tabindex="-1">
  <header>
    <div>
      <h2 id="file-trans-title">Translate Excel {mode === "folder" ? "Folder" : "File"}</h2>
      <p>{mode === "folder" ? "Scans all .xlsx files in a folder and creates translated copies without overwriting sources." : "Creates a new workbook and never overwrites the source."}</p>
    </div>
    <button class="close" onclick={onclose} disabled={running} aria-label="Close">×</button>
  </header>
  <main>
    <div class="mode-tabs" role="tablist" aria-label="Translation scope">
      <button type="button" role="tab" aria-selected={mode === "file"} class:active={mode === "file"} onclick={() => { mode = "file"; error = ""; }} disabled={running}>Single file</button>
      <button type="button" role="tab" aria-selected={mode === "folder"} class:active={mode === "folder"} onclick={() => { mode = "folder"; error = ""; }} disabled={running}>Folder (batch)</button>
    </div>

    {#if mode === "file"}
      <label>Input workbook<div class="path"><input readonly value={inputPath} placeholder="Select an .xlsx file"/><button onclick={chooseInput} disabled={running}>Browse...</button></div></label>
      <label>Output workbook<div class="path"><input readonly value={outputPath} placeholder="Choose output file"/><button onclick={chooseOutput} disabled={running}>Browse...</button></div></label>
    {:else}
      <label>Input folder<div class="path"><input readonly value={inputDir} placeholder="Select a folder containing .xlsx files"/><button onclick={chooseInputDir} disabled={running}>Browse...</button></div></label>
      <label>Output folder<div class="path"><input readonly value={outputDir} placeholder="Defaults to the same folder"/><button onclick={useSameOutputDir} disabled={running || !inputDir} title="Write translated files into the same input folder">Same</button><button onclick={chooseOutputDir} disabled={running}>Browse...</button></div></label>
      <div class="checks">
        <label><input type="checkbox" bind:checked={recursive} onchange={() => inspectFolder()} disabled={running}/> Include subfolders</label>
        <label><input type="checkbox" bind:checked={skipExisting} disabled={running}/> Skip existing output files</label>
      </div>
      {#if folderInfo}
        <div class="folder-summary">
          <div>
            <strong>{folderInfo.count}</strong> Excel file{folderInfo.count === 1 ? "" : "s"} queued
            <span>· {folderInfo.sameFolder ? `Writes *_${targetLang}.xlsx in same folder` : "Mirrors filenames into output folder"}</span>
          </div>
          {#if folderInfo.files.length}
            <details>
              <summary>Preview files ({folderInfo.files.length})</summary>
              <div class="file-list">
                {#each folderInfo.files.slice(0, 50) as item}
                  <div><code>{item.relativePath}</code> → <code>{outputFileLabel(item)}</code></div>
                {/each}
                {#if folderInfo.files.length > 50}
                  <div class="more">...and {folderInfo.files.length - 50} more</div>
                {/if}
              </div>
            </details>
          {/if}
        </div>
      {/if}
    {/if}

    <div class="row">
      <label>Engine<select bind:value={engine} disabled={running}>{#each engines as item}<option value={item}>{item}</option>{/each}</select></label>
      <label>From<select bind:value={sourceLang} disabled={running}><option value="ja">Japanese</option><option value="vi">Vietnamese</option><option value="en">English</option></select></label>
      <button class="swap" onclick={swap} disabled={running}>Swap</button>
      <label>To<select bind:value={targetLang} onchange={() => { if (inputPath) outputPath = suggestedOutput(inputPath); if (mode === "folder" && inputDir) inspectFolder(); }} disabled={running}><option value="vi">Vietnamese</option><option value="ja">Japanese</option><option value="en">English</option></select></label>
    </div>

    <div class="checks">
      <label><input type="checkbox" bind:checked={skipFormulas} disabled={running}/> Skip formulas</label>
      <label><input type="checkbox" bind:checked={skipProductCodes} disabled={running}/> Skip product codes</label>
    </div>

    {#if mode === "file" && sheets.length}
      <fieldset><legend>Sheets ({workbookCells} populated cells)</legend><div class="sheet-list">{#each sheets as sheet}<label><input type="checkbox" checked={!excludedSheets.includes(sheet)} onchange={event => toggleSheet(sheet, !event.currentTarget.checked)} disabled={running}/>{sheet}</label>{/each}</div></fieldset>
    {/if}

    <label>Excluded columns<input bind:value={excludedColumns} placeholder="Example: A, C, AA" disabled={running}/></label>
    <label>Excluded ranges<input bind:value={excludedRanges} placeholder="Example: A1:D20, Sheet2!F:F, 'Sales Data'!2:5" disabled={running}/><small>Separate ranges with commas. A range without a sheet name applies to every selected sheet.</small></label>

    {#if running && mode === "file"}
      <div class="progress"><div><span>{progress.phase}</span><span>{progress.completed}/{progress.total}</span></div><progress max={Math.max(1, progress.total)} value={progress.completed}></progress><small>{progress.translated} translated · {progress.skipped} skipped · {progress.failed} failed</small></div>
    {:else if running && mode === "folder"}
      <div class="progress">
        <div><span>File {folderProgress.fileIndex}/{folderProgress.totalFiles}: {folderProgress.currentFile || folderProgress.phase}</span><span>{folderProgress.fileCompleted}/{folderProgress.fileTotal}</span></div>
        <progress max={Math.max(1, folderProgress.totalFiles)} value={folderProgress.translatedFiles + folderProgress.skippedFiles + folderProgress.failedFiles}></progress>
        <small>{folderProgress.phase} · {folderProgress.translatedFiles} done · {folderProgress.skippedFiles} skipped · {folderProgress.failedFiles} failed · {folderProgress.translatedCells} cells</small>
      </div>
    {/if}

    {#if mode === "file" && result}
      <div class="result"><strong>Completed</strong><span>{result.translated} cells translated · {result.failed} failed · {result.skipped} skipped</span><code>{result.outputPath}</code><div class="result-actions"><button onclick={openOutput}>Open output folder</button><span>Log: {result.logPath}</span></div>{#if result.errors.length}<details><summary>Cell errors ({result.errors.length})</summary>{#each result.errors as item}<div>{item}</div>{/each}</details>{/if}</div>
    {/if}

    {#if mode === "folder" && folderResult}
      <div class="result">
        <strong>Completed folder ({folderResult.totalFiles} files)</strong>
        <span>{folderResult.translatedFiles} translated · {folderResult.skippedFiles} skipped · {folderResult.failedFiles} failed · {folderResult.translatedCells} cells</span>
        <code>{folderResult.outputDir}</code>
        <div class="result-actions"><button onclick={openFolderOutput}>Open output folder</button></div>
        {#if folderResult.files.length}
          <details open={folderResult.failedFiles > 0}>
            <summary>File details ({folderResult.files.length})</summary>
            <div class="file-list">
              {#each folderResult.files as item}
                <div><strong>[{item.status}]</strong> <code>{item.relativePath}</code> {#if item.status === "translated"}({item.translated} cells){:else if item.error}— {item.error}{/if}</div>
              {/each}
            </div>
          </details>
        {/if}
        {#if folderResult.errors.length}
          <details><summary>Errors ({folderResult.errors.length})</summary>{#each folderResult.errors as item}<div>{item}</div>{/each}</details>
        {/if}
      </div>
    {/if}

    {#if error}<p class="error">{error}</p>{/if}
    {#if mode === "file" && resumeAvailable}<p class="resume-note">Completed batches were saved. Resume will skip them automatically.</p>{/if}
  </main>
  <footer>
    {#if running}<button onclick={cancel}>Cancel</button>{:else}<button onclick={onclose}>Close</button>{/if}
    <button
      class="primary"
      onclick={start}
      disabled={running || (mode === "file" ? (!inputPath || !outputPath) : (!inputDir || !folderInfo || folderInfo.count === 0))}
    >
      {running ? "Translating..." : mode === "file" && resumeAvailable ? "Resume" : mode === "folder" ? "Translate Folder" : "Translate"}
    </button>
  </footer>
</div></div>

<style>
.overlay{position:fixed;inset:0;z-index:1600;display:grid;place-items:center;padding:12px;background:rgba(0,0,0,.55)}
.dialog{width:min(680px,calc(100vw - 24px));max-height:calc(100vh - 24px);display:flex;flex-direction:column;color:var(--fg);background:var(--bg3);border:1px solid var(--border);border-top:3px solid var(--accent);border-radius:8px;box-shadow:0 16px 48px rgba(0,0,0,.48)}
header{display:flex;justify-content:space-between;padding:14px 16px;border-bottom:1px solid var(--border)}
h2,p{margin:0}
h2{font-size:15px}
header p{margin-top:4px;color:var(--fg2);font-size:11px}
.close{border:0;background:transparent;font-size:22px}
main{display:grid;gap:12px;padding:16px;overflow:auto}
.mode-tabs{display:flex;gap:6px}
.mode-tabs button{flex:1;height:28px;background:var(--bg2);color:var(--fg2)}
.mode-tabs button.active{color:var(--fg);border-color:var(--accent);font-weight:600}
label{display:grid;gap:5px;color:var(--fg2);font-size:11px}
label small{font-size:10px}
.path,.row,.checks{display:flex;align-items:end;gap:7px}
.path input{flex:1}
.row label{flex:1}
.swap{margin-bottom:1px}
.checks label,.sheet-list label{display:flex;align-items:center;gap:5px;color:var(--fg)}
input,select,button{height:29px;box-sizing:border-box;border:1px solid var(--border);border-radius:3px;background:var(--combo-bg);color:var(--fg);font:inherit;font-size:11px;padding:0 8px}
button{cursor:pointer}
input[type="checkbox"]{height:auto}
fieldset{margin:0;padding:8px;border:1px solid var(--border);border-radius:4px}
legend{color:var(--fg2);font-size:11px}
.sheet-list{display:flex;flex-wrap:wrap;gap:7px 14px;max-height:90px;overflow:auto}
.folder-summary{display:grid;gap:6px;padding:8px 10px;background:var(--bg2);border:1px solid var(--border);border-radius:4px;font-size:11px}
.folder-summary span{color:var(--fg2)}
.file-list{display:grid;gap:3px;max-height:110px;overflow:auto;margin-top:5px;font-size:10px;color:var(--fg2)}
.file-list code{font-size:10px;color:var(--fg);overflow-wrap:anywhere}
.more{font-style:italic}
.progress,.result{display:grid;gap:5px}
.progress>div{display:flex;justify-content:space-between;gap:8px;font-size:11px}
.progress>div span:first-child{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.progress progress{width:100%;height:8px}
.progress small,.result span{color:var(--fg2);font-size:11px}
.result{padding:9px;background:var(--bg2);border:1px solid var(--border);border-radius:4px}
.result code{font-size:10px;overflow-wrap:anywhere}
.result-actions{display:flex;align-items:center;gap:8px;min-width:0}
.result-actions span{overflow-wrap:anywhere}
.result details{font-size:11px;color:var(--warning)}
.error{color:var(--error);font-size:11px}
.resume-note{color:var(--warning);font-size:11px}
footer{display:flex;justify-content:flex-end;gap:7px;padding:12px 16px;border-top:1px solid var(--border)}
.primary{color:var(--bg);border-color:var(--accent);background:var(--accent)}
button:disabled{opacity:.55;cursor:default}
</style>
