// gptype content script: tracks the focused editor and inserts dictated
// text at the caret. Insertion strategy, in order:
//   input/textarea  -> document.execCommand("insertText"), fallback native
//                      value setter + selection restore + InputEvent
//   contenteditable -> restore saved Range, execCommand("insertText"),
//                      fallback cancelable beforeinput + text node insert
//   anything else   -> { ok:false, reason:"unsupported-editor" } so the
//                      desktop falls back to OS-level paste.
// Never uses innerHTML for insertion.

type EditorKind = "input" | "textarea" | "contenteditable" | "canvas" | "unknown";

let savedRange: Range | null = null;

function kindOf(el: Element | null): EditorKind {
  if (!el) return "unknown";
  if (el instanceof HTMLTextAreaElement) return "textarea";
  if (el instanceof HTMLInputElement) return "input";
  if (el instanceof HTMLElement && el.isContentEditable) return "contenteditable";
  if (el instanceof HTMLCanvasElement) return "canvas";
  return "unknown";
}

function focusKind(): EditorKind {
  return kindOf(document.activeElement);
}

function reportFocus(): void {
  try {
    chrome.runtime.sendMessage({ gptype: "editor_focused", kind: focusKind() }).catch(() => undefined);
  } catch {
    /* extension context invalidated (page reload) — harmless */
  }
}

document.addEventListener("focusin", (ev) => {
  const t = ev.target;
  if (t instanceof HTMLElement && t.isContentEditable) {
    const sel = window.getSelection();
    if (sel && sel.rangeCount > 0) savedRange = sel.getRangeAt(0).cloneRange();
  }
  reportFocus();
}, true);

document.addEventListener("selectionchange", () => {
  const sel = window.getSelection();
  const a = document.activeElement;
  if (a instanceof HTMLElement && a.isContentEditable && sel && sel.rangeCount > 0) {
    savedRange = sel.getRangeAt(0).cloneRange();
  }
});

function insertIntoField(el: HTMLInputElement | HTMLTextAreaElement, text: string): boolean {
  el.focus();
  const ok = document.execCommand("insertText", false, text);
  if (ok) return true;
  const proto = el instanceof HTMLTextAreaElement
    ? HTMLTextAreaElement.prototype
    : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
  if (!setter) return false;
  const start = el.selectionStart ?? el.value.length;
  const end = el.selectionEnd ?? el.value.length;
  const next = el.value.slice(0, start) + text + el.value.slice(end);
  setter.call(el, next);
  const caret = start + text.length;
  try { el.setSelectionRange(caret, caret); } catch { /* some input types reject */ }
  el.dispatchEvent(new InputEvent("input", { bubbles: true, data: text, inputType: "insertText" }));
  el.dispatchEvent(new Event("change", { bubbles: true }));
  return el.value.includes(text);
}

function insertIntoEditable(el: HTMLElement, text: string): boolean {
  el.focus();
  const sel = window.getSelection();
  if (!sel) return false;
  if (savedRange && el.contains(savedRange.commonAncestorContainer)) {
    sel.removeAllRanges();
    sel.addRange(savedRange.cloneRange());
  }
  if (document.execCommand("insertText", false, text)) return true;
  // Fallback: give frameworks (ProseMirror/Lexical/Slate, Monaco-like
  // contenteditables) a cancelable beforeinput; if unhandled, splice a
  // text node at the caret ourselves.
  const ev = new InputEvent("beforeinput", {
    bubbles: true, cancelable: true, inputType: "insertText", data: text,
  });
  const handled = !el.dispatchEvent(ev);
  if (handled) return true;
  if (sel.rangeCount === 0) return false;
  const range = sel.getRangeAt(0);
  range.deleteContents();
  const node = document.createTextNode(text);
  range.insertNode(node);
  const after = document.createRange();
  after.setStartAfter(node);
  after.collapse(true);
  sel.removeAllRanges();
  sel.addRange(after);
  savedRange = sel.rangeCount > 0 ? sel.getRangeAt(0).cloneRange() : null;
  el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText", data: text }));
  return true;
}

function insertText(text: string): { ok: boolean; reason?: string } {
  const el = document.activeElement;
  const kind = kindOf(el);
  try {
    if ((el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement)
      && !el.disabled && !el.readOnly) {
      return insertIntoField(el, text) ? { ok: true } : { ok: false, reason: "field-insert-failed" };
    }
    if (el instanceof HTMLElement && el.isContentEditable) {
      return insertIntoEditable(el, text) ? { ok: true } : { ok: false, reason: "editable-insert-failed" };
    }
  } catch {
    return { ok: false, reason: "insert-threw" };
  }
  return { ok: false, reason: kind === "canvas" ? "canvas-editor" : "unsupported-editor" };
}

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  if (message && message.gptype === "insert_request" && typeof message.text === "string") {
    sendResponse(insertText(message.text));
    return false;
  }
  return false;
});

reportFocus();
