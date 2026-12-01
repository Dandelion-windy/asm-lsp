import path = require("path");
import * as vscode from "vscode";
import {
  Executable,
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
  Middleware,
} from "vscode-languageclient/node";

const ASM_LANGUAGES = ["asm", "riscv", "arm", "arm64", "x86"] as const;
const ASM_LANGUAGE_SET = new Set<string>(ASM_LANGUAGES);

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

const middleware: Middleware = {
  provideCompletionItem: async (document, position, context, token, next) => {
    await new Promise((r) => setTimeout(r, 1));

    const result = await next(document, position, context, token);

    // Extract the full assembly token prefix (preserving leading `.`, `%` and dotted mnemonics)
    const linePrefix = document.lineAt(position.line).text.slice(0, position.character);
    const typedPrefix = linePrefix.match(/[A-Za-z0-9_.@%]*$/)?.[0] || "";
    const prefixLc = typedPrefix.toLowerCase();
    const strippedSigil = prefixLc.startsWith("%") ? prefixLc.slice(1) : null;

    const getLabelText = (item: vscode.CompletionItem): string =>
      typeof item.label === "string" ? item.label : item.label.label;

    const matchesPrefix = (item: vscode.CompletionItem): boolean => {
      if (!prefixLc) {
        return true;
      }
      const labelLc = getLabelText(item).toLowerCase();
      if (labelLc.startsWith(prefixLc)) {
        return true;
      }
      if (
        strippedSigil !== null &&
        !labelLc.startsWith("%") &&
        labelLc.startsWith(strippedSigil)
      ) {
        return true;
      }
      return false;
    };

    const bySortOrder = (
      a: vscode.CompletionItem,
      b: vscode.CompletionItem
    ): number => {
      const sa = a.sortText ?? getLabelText(a);
      const sb = b.sortText ?? getLabelText(b);
      return sa < sb ? -1 : sa > sb ? 1 : 0;
    };

    // In case the server returns the array directly
    if (Array.isArray(result)) {
      return result.filter(matchesPrefix).sort(bySortOrder).slice(0, 300);
    }

    // In case the server returns `CompletionList`
    if (result && Array.isArray(result.items)) {
      result.items = result.items
        .filter(matchesPrefix)
        .sort(bySortOrder)
        .slice(0, 300);
      return result;
    }

    return result;
  },
};

let client: LanguageClient | undefined;
let clientReady = false;
let statusBarItem: vscode.StatusBarItem | undefined;
let statusUpdateSeq = 0;

function serverExecutable() {
  const platform = process.platform;
  const arch = process.arch;
  const exe = platform === "win32" ? "asm-lsp.exe" : "asm-lsp";
  return path.join(__dirname, "..", "bin", `${platform}-${arch}`, exe);
}

function fallbackArchLabel(languageId: string): string {
  switch (languageId) {
    case "riscv":
      return "riscv";
    case "arm64":
      return "arm64";
    case "arm":
      return "arm";
    case "x86":
      return "x86/x86-64";
    default:
      return "auto";
  }
}

function formatSourceDescription(source: ActiveConfigResponse["source"], languageId: string): string {
  switch (source) {
    case "project_config":
      return ".asm-lsp.toml (project)";
    case "default_config":
      return ".asm-lsp.toml (default_config)";
    case "language_mode":
      return `VS Code language mode (${languageId})`;
    case "compile_commands":
      return "compile_commands.json / compile_flags.txt";
    case "fallback":
      return "default host architecture";
  }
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
  if (!editor || !ASM_LANGUAGE_SET.has(editor.document.languageId)) {
    statusBarItem.hide();
    return null;
  }

  const seq = ++statusUpdateSeq;
  const doc = editor.document;
  const fallback = fallbackArchLabel(doc.languageId);

  statusBarItem.text = `$(chip) ASM: ${fallback}`;
  statusBarItem.tooltip = "Click to switch assembly architecture & syntax highlighting";
  statusBarItem.show();

  const active = await queryActiveConfig(doc);
  if (seq !== statusUpdateSeq || vscode.window.activeTextEditor?.document !== doc) {
    return active;
  }

  if (active) {
    const suffix =
      active.source === "project_config" || active.source === "default_config"
        ? " (config)"
        : active.source === "compile_commands"
          ? " (auto)"
          : active.source === "fallback"
            ? " (default)"
            : "";
    statusBarItem.text = `$(chip) ASM: ${active.arch}${suffix}`;
    statusBarItem.tooltip =
      `Architecture: ${active.arch} (${active.assembler})\n` +
      `Source: ${formatSourceDescription(active.source, doc.languageId)}\n` +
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
    vscode.workspace.onDidOpenTextDocument((doc) => {
      if (vscode.window.activeTextEditor?.document === doc) {
        void updateStatusBar(vscode.window.activeTextEditor);
      }
    })
  );

  void updateStatusBar(vscode.window.activeTextEditor);

  if (!serverPath) {
    vscode.window.showErrorMessage(
      "[asm-lsp] Environment variable SERVER_PATH is not set. Please set it to the asm-lsp binary."
    );
    return;
  }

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
    debug: run, // Use the same configuration for both run and debug modes
    // NOTE: Debug disabled by not declaring `debug`
  };

  const documentSelector = ASM_LANGUAGES.flatMap((language) => [
    { scheme: "file", language },
    { scheme: "untitled", language },
  ]);

  const clientOptions: LanguageClientOptions = {
    documentSelector,
    diagnosticPullOptions: {
      onChange: true,
      onSave: true,
    },
    synchronize: {
      fileEvents: vscode.workspace.createFileSystemWatcher("**/.clientrc"),
    },
    middleware,
  };

  try {
    client = new LanguageClient(
      "asm-lsp",
      "ASM Language Server",
      serverOptions,
      clientOptions
    );

    client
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
  return client ? client.stop() : undefined;
}
