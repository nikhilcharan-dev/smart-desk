// Monaco is heavy, so it lives in the same lazy chunk as FileEditor instead of
// the app entry. FileEditor imports this before `@monaco-editor/react`, which
// guarantees the loader is configured before the first <Editor> mounts.
//
// Only the editor and the grammars FileEditor maps files to are imported. The
// `monaco-editor` entry point would also bundle ~80 grammars and the TypeScript,
// CSS, HTML and JSON language services, whose workers add ~9 MB to the app.
// Adding a language to FileEditor's `detectLanguage` needs its import here.
//
// Vite-bundled workers instead of AMD dynamic loading.
import { loader } from "@monaco-editor/react";
import * as monaco from "monaco-editor/esm/vs/editor/edcore.main.js";
import editorWorker from "monaco-editor/esm/vs/editor/editor.worker?worker";

import "monaco-editor/esm/vs/basic-languages/css/css.contribution.js";
import "monaco-editor/esm/vs/basic-languages/html/html.contribution.js";
import "monaco-editor/esm/vs/basic-languages/ini/ini.contribution.js";
import "monaco-editor/esm/vs/basic-languages/javascript/javascript.contribution.js";
import "monaco-editor/esm/vs/basic-languages/markdown/markdown.contribution.js";
import "monaco-editor/esm/vs/basic-languages/python/python.contribution.js";
import "monaco-editor/esm/vs/basic-languages/rust/rust.contribution.js";
import "monaco-editor/esm/vs/basic-languages/shell/shell.contribution.js";
import "monaco-editor/esm/vs/basic-languages/typescript/typescript.contribution.js";
import "monaco-editor/esm/vs/basic-languages/xml/xml.contribution.js";
import "monaco-editor/esm/vs/basic-languages/yaml/yaml.contribution.js";
import { createTokenizationSupport } from "monaco-editor/esm/vs/language/json/tokenization.js";

// JSON has no basic grammar: its highlighting is part of the JSON language
// service. Register just the tokenizer, which needs no worker.
monaco.languages.register({ id: "json", aliases: ["JSON", "json"] });
monaco.languages.setTokensProvider("json", createTokenizationSupport(true));
monaco.languages.setLanguageConfiguration("json", {
    wordPattern: /(-?\d*\.\d\w*)|([^[{\]}:",\s]+)/g,
    comments: { lineComment: "//", blockComment: ["/*", "*/"] },
    brackets: [["{", "}"], ["[", "]"]],
    autoClosingPairs: [
        { open: "{", close: "}", notIn: ["string"] },
        { open: "[", close: "]", notIn: ["string"] },
        { open: '"', close: '"', notIn: ["string"] },
    ],
});

self.MonacoEnvironment = {
    getWorker() {
        return new editorWorker();
    },
};

loader.config({ monaco });
