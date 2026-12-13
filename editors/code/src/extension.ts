import path = require("path");
import * as vscode from "vscode";
import {
  Executable,
  LanguageClient,
  LanguageClientOptions,
  NotificationType,
  Range as LspRange,
  ServerOptions,
  TextDocumentIdentifier,
} from "vscode-languageclient/node";

interface InactiveRegionsParams {
  textDocument: TextDocumentIdentifier;
  regions: LspRange[];
}

const inactiveRegionsNotification = new NotificationType<InactiveRegionsParams>(
  "asm-lsp/inactiveRegions"
);

interface ActiveConfigResponse {
  arch: string;
  assembler: string;
  source:
    | "project_config"
    | "default_config"
    | "language_mode"
    | "compile_commands"
    | "fallback";
}

interface ArchChoice extends vscode.QuickPickItem {
  languageId: string;
  shortName: string;
}

const ARCH_CHOICES: ArchChoice[] = [
  {
    label: "$(sparkle) Auto",
    description: "Detect from .asm-lsp.toml / compile_commands.json",
    languageId: "asm",
    shortName: "Auto",
  },
  {
    label: "$(chip) RISC-V",
    description: "RISC-V (RV32/RV64) — syntax highlighting + LSP",
    languageId: "riscv",
    shortName: "riscv",
  },
  {
    label: "$(chip) ARM64 / AArch64",
    description: "ARM 64-bit — syntax highlighting + LSP",
    languageId: "arm64",
    shortName: "arm64",
  },
  {
    label: "$(chip) ARM (32-bit)",
    description: "ARM 32-bit / Thumb — syntax highlighting + LSP",
    languageId: "arm",
    shortName: "arm",
  },
  {
    label: "$(chip) x86 / x86-64",
    description: "x86 / x86-64 (GAS & Intel/NASM) — syntax highlighting + LSP",
    languageId: "x86",
    shortName: "x86/x86-64",
  },
];

const ARCH_BY_LANG = new Map(ARCH_CHOICES.map((c) => [c.languageId, c]));

const SOURCE_META: Record<
  ActiveConfigResponse["source"],
  { suffix: string; describe: (languageId: string) => string }
> = {
  project_config: {
    suffix: " (config)",
    describe: () => ".asm-lsp.toml (project)",
  },
  default_config: {
    suffix: " (config)",
    describe: () => ".asm-lsp.toml (default_config)",
  },
  language_mode: {
    suffix: "",
    describe: (languageId) => `VS Code language mode (${languageId})`,
  },
  compile_commands: {
    suffix: " (auto)",
    describe: () => "compile_commands.json / compile_flags.txt",
  },
  fallback: {
    suffix: " (default)",
    describe: () => "default host architecture",
  },
};

let client: LanguageClient | undefined;
let clientReady = false;
let statusBarItem: vscode.StatusBarItem | undefined;
let statusUpdateSeq = 0;
let inactiveRegionDecoration: vscode.TextEditorDecorationType | undefined;
const inactiveRegionsByUri = new Map<string, vscode.Range[]>();

function applyInactiveRegions(editor: vscode.TextEditor) {
  if (!inactiveRegionDecoration) {
    return;
  }
  const ranges = inactiveRegionsByUri.get(editor.document.uri.toString()) ?? [];
  editor.setDecorations(inactiveRegionDecoration, ranges);
}

function serverExecutable() {
  const platform = process.platform;
  const arch = process.arch;
  const exe = platform === "win32" ? "asm-lsp.exe" : "asm-lsp";
  return path.join(__dirname, "..", "bin", `${platform}-${arch}`, exe);
}

async function queryActiveConfig(
  doc: vscode.TextDocument
): Promise<ActiveConfigResponse | null> {
  if (!client || !clientReady) {
    return null;
  }
  try {
    const resp = await client.sendRequest<ActiveConfigResponse | null>(
      "asm-lsp/activeConfig",
      {
        uri: doc.uri.toString(),
        languageId: doc.languageId,
      }
    );
    return resp ?? null;
  } catch {
    return null;
  }
}

async function updateStatusBar(
  editor: vscode.TextEditor | undefined
): Promise<ActiveConfigResponse | null> {
  if (!statusBarItem) {
    return null;
  }
  if (!editor || !ARCH_BY_LANG.has(editor.document.languageId)) {
    statusBarItem.hide();
    return null;
  }

  const seq = ++statusUpdateSeq;
  const doc = editor.document;
  const fallback = (ARCH_BY_LANG.get(doc.languageId)?.shortName ?? "auto").toLowerCase();

  statusBarItem.text = `$(chip) ASM: ${fallback}`;
  statusBarItem.tooltip = "Click to switch assembly architecture & syntax highlighting";
  statusBarItem.show();

  const active = await queryActiveConfig(doc);
  if (seq !== statusUpdateSeq || vscode.window.activeTextEditor?.document !== doc) {
    return active;
  }

  if (active) {
    const meta = SOURCE_META[active.source];
    statusBarItem.text = `$(chip) ASM: ${active.arch}${meta.suffix}`;
    statusBarItem.tooltip =
      `Architecture: ${active.arch} (${active.assembler})\n` +
      `Source: ${meta.describe(doc.languageId)}\n` +
      `Click to switch architecture & syntax highlighting`;
  }

  return active;
}

export function activate(context: vscode.ExtensionContext) {
  const serverPath = process.env.SERVER_PATH || serverExecutable();

  statusBarItem = vscode.window.createStatusBarItem(
    vscode.StatusBarAlignment.Right,
    100
  );
  statusBarItem.command = "asm-lsp.selectArchitecture";
  context.subscriptions.push(statusBarItem);

  inactiveRegionDecoration = vscode.window.createTextEditorDecorationType({
    isWholeLine: true,
    opacity: "0.55",
  });
  context.subscriptions.push(inactiveRegionDecoration);

  const selectArchCmd = vscode.commands.registerCommand(
    "asm-lsp.selectArchitecture",
    async () => {
      const editor = vscode.window.activeTextEditor;
      if (!editor) {
        return;
      }
      const currentLang = editor.document.languageId;
      const items = ARCH_CHOICES.map((choice) => ({
        ...choice,
        detail: choice.languageId === currentLang ? "$(check) Current" : undefined,
      }));

      const picked = await vscode.window.showQuickPick(items, {
        placeHolder: "Select assembly architecture (updates LSP & syntax highlighting)",
      });
      if (!picked) {
        return;
      }

      const updatedDoc = await vscode.languages.setTextDocumentLanguage(
        editor.document,
        picked.languageId
      );
      const active = await updateStatusBar(
        vscode.window.activeTextEditor?.document === updatedDoc
          ? vscode.window.activeTextEditor
          : editor
      );
      if (
        picked.languageId !== "asm" &&
        active &&
        (active.source === "project_config" || active.source === "default_config")
      ) {
        vscode.window.showInformationMessage(
          `[asm-lsp] Syntax highlighting switched to ${picked.shortName}. ` +
            `LSP architecture remains "${active.arch}" due to explicit .asm-lsp.toml configuration.`
        );
      }
    }
  );
  context.subscriptions.push(selectArchCmd);

  context.subscriptions.push(
    vscode.window.onDidChangeActiveTextEditor((editor) => {
      void updateStatusBar(editor);
    }),
    vscode.window.onDidChangeVisibleTextEditors((editors) => {
      for (const editor of editors) {
        applyInactiveRegions(editor);
      }
    }),
    vscode.workspace.onDidOpenTextDocument((doc) => {
      if (vscode.window.activeTextEditor?.document === doc) {
        void updateStatusBar(vscode.window.activeTextEditor);
      }
    }),
    vscode.workspace.onDidCloseTextDocument((doc) => {
      inactiveRegionsByUri.delete(doc.uri.toString());
    })
  );

  void updateStatusBar(vscode.window.activeTextEditor);

  const run: Executable = {
    command: serverPath,
    options: {
      env: {
        ...process.env,
      },
    },
  };

  const serverOptions: ServerOptions = {
    run,
    debug: run,
  };

  const documentSelector = ARCH_CHOICES.flatMap(({ languageId: language }) => [
    { scheme: "file", language },
    { scheme: "untitled", language },
  ]);

  const clientOptions: LanguageClientOptions = {
    documentSelector,
    diagnosticPullOptions: {
      onChange: true,
      onSave: true,
    },
  };

  try {
    const languageClient = new LanguageClient(
      "asm-lsp",
      "ASM Language Server",
      serverOptions,
      clientOptions
    );
    client = languageClient;

    context.subscriptions.push(
      languageClient.onNotification(inactiveRegionsNotification, (params) => {
        const uri = languageClient.protocol2CodeConverter
          .asUri(params.textDocument.uri)
          .toString();
        const ranges = params.regions.map((r) =>
          languageClient.protocol2CodeConverter.asRange(r)
        );
        if (ranges.length > 0) {
          inactiveRegionsByUri.set(uri, ranges);
        } else {
          inactiveRegionsByUri.delete(uri);
        }
        for (const editor of vscode.window.visibleTextEditors) {
          if (editor.document.uri.toString() === uri) {
            applyInactiveRegions(editor);
          }
        }
      })
    );

    languageClient
      .start()
      .then(() => {
        clientReady = true;
        console.log("asm-lsp started at:", serverPath);
        void updateStatusBar(vscode.window.activeTextEditor);
      })
      .catch((err) => {
        clientReady = false;
        vscode.window.showErrorMessage(
          `[asm-lsp] Failed to start language server: ${err.message}`
        );
        console.error(err);
      });
  } catch (err: any) {
    vscode.window.showErrorMessage(
      `[asm-lsp] Unexpected error while starting language server: ${err.message}`
    );
  }
}

export function deactivate(): Thenable<void> | undefined {
  clientReady = false;
  inactiveRegionsByUri.clear();
  inactiveRegionDecoration = undefined;
  return client ? client.stop() : undefined;
}
