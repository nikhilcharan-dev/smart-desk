// Monaco is heavy, so it lives in the same lazy chunk as FileEditor instead of
// the app entry. FileEditor imports this before `@monaco-editor/react`, which
// guarantees the loader is configured before the first <Editor> mounts.
//
// Vite-bundled workers instead of AMD dynamic loading.
import { loader } from "@monaco-editor/react";
import * as monaco from "monaco-editor";
import editorWorker from "monaco-editor/esm/vs/editor/editor.worker?worker";

self.MonacoEnvironment = {
    getWorker() {
        return new editorWorker();
    },
};

loader.config({ monaco });
