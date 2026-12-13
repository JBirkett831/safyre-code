#!/usr/bin/env python3
"""A tiny stand-in language server for checks (Python standard library only).

Speaks Content-Length framed JSON-RPC on stdin/stdout:
- initialize -> full-text sync, hover, completion ("." triggers)
- didOpen / didChange -> diagnostics: every "oops" is an error, every "hmm"
  a warning (columns in UTF-16 units, so emoji count as two)
- hover -> the word under the position, as markdown
- completion -> a few fixed suggestions
- after `initialized` it asks the client one question (workspace/configuration)
  and sends a showMessage (the editor must answer the first, ignore the second)
- exits on `exit` or when stdin closes

FAKE_LSP_LOG=<file> appends one line per message received.

Modes (arguments), for checking how the editor copes:
  --slow      diagnostics come 1 s late and say no version
  --garbage   after starting, sends a message with an impossible length
  --refuse    answers initialize with an error
  --stubborn  ignores `exit` and the end of its input (keeps running)
"""
import json
import os
import re
import sys
import threading
import time

MODES = set(sys.argv[1:])
LOCK = threading.Lock()
LOG = os.environ.get("FAKE_LSP_LOG")
docs = {}


def log(text):
    if LOG:
        with open(LOG, "a") as f:
            f.write(text + "\n")


def send(msg):
    msg["jsonrpc"] = "2.0"
    body = json.dumps(msg).encode()
    with LOCK:
        sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        sys.stdout.buffer.flush()


def read():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        name, _, value = line.decode().partition(":")
        if name.lower() == "content-length":
            length = int(value)
    body = sys.stdin.buffer.read(length or 0)
    return json.loads(body) if body else None


def u16(s):
    return len(s.encode("utf-16-le")) // 2


def diagnostics(uri):
    out = []
    for n, line in enumerate(docs.get(uri, "").split("\n")):
        for word, sev, msg in (("oops", 1, "Something is wrong here"), ("hmm", 2, "This looks odd")):
            for m in re.finditer(word, line):
                a, b = u16(line[: m.start()]), u16(line[: m.end()])
                out.append({"range": {"start": {"line": n, "character": a}, "end": {"line": n, "character": b}},
                            "severity": sev, "message": msg, "source": "fake"})
    msg = {"method": "textDocument/publishDiagnostics", "params": {"uri": uri, "diagnostics": out}}
    if "--slow" in MODES:
        threading.Timer(1.0, send, [msg]).start()
    else:
        send(msg)


def word_at(uri, pos):
    lines = docs.get(uri, "").split("\n")
    if pos["line"] >= len(lines):
        return None
    line = lines[pos["line"]]
    # UTF-16 column -> Python index
    units, idx = 0, 0
    while idx < len(line) and units < pos["character"]:
        units += u16(line[idx])
        idx += 1
    for m in re.finditer(r"\w+", line):
        if m.start() <= idx <= m.end():
            return m.group()
    return None


def main():
    while True:
        msg = read()
        if msg is None:
            log("stdin closed")
            if "--stubborn" in MODES:
                while True:
                    time.sleep(60)
            return
        method, mid, params = msg.get("method"), msg.get("id"), msg.get("params") or {}
        log(f"{method or 'reply'} {json.dumps(params.get('textDocument', {}).get('uri')) if method else msg.get('id')}")
        if method == "initialize":
            log(f"processId {params.get('processId')} root {params.get('rootUri')}")
            if "--refuse" in MODES:
                send({"id": mid, "error": {"code": -32603, "message": "won't start"}})
                continue
            send({"id": mid, "result": {"capabilities": {
                "textDocumentSync": 1, "hoverProvider": True,
                "completionProvider": {"triggerCharacters": ["."]}}}})
        elif method == "initialized" and "--garbage" in MODES:
            with LOCK:
                sys.stdout.buffer.write(b"Content-Length: 99999999999999999999999\r\n\r\n{")
                sys.stdout.buffer.flush()
        elif method == "initialized":
            send({"id": "ask-1", "method": "workspace/configuration", "params": {"items": [{"section": "fake"}]}})
            send({"method": "window/showMessage", "params": {"type": 1, "message": "fake server says hi"}})
        elif method == "textDocument/didOpen":
            td = params["textDocument"]
            docs[td["uri"]] = td["text"]
            diagnostics(td["uri"])
        elif method == "textDocument/didChange":
            uri = params["textDocument"]["uri"]
            docs[uri] = params["contentChanges"][-1]["text"]
            diagnostics(uri)
        elif method == "textDocument/didClose":
            docs.pop(params["textDocument"]["uri"], None)
        elif method == "textDocument/hover":
            w = word_at(params["textDocument"]["uri"], params["position"])
            send({"id": mid, "result": {"contents": {"kind": "markdown", "value": f"**{w}** (fake hover)\n\nA word in this file."}} if w else None})
        elif method == "textDocument/completion":
            send({"id": mid, "result": {"isIncomplete": False, "items": [
                {"label": "hello_world", "kind": 3, "detail": "fake function"},
                {"label": "helper", "kind": 6, "detail": "fake value", "insertText": "helper"},
                {"label": "help_me", "insertText": "help_me()"},
                {"label": "other", "detail": "never matches he"}]}})
        elif method == "shutdown":
            send({"id": mid, "result": None})
        elif method == "exit":
            if "--stubborn" not in MODES:
                return
        elif mid is not None and method:
            send({"id": mid, "error": {"code": -32601, "message": "not here"}})


if __name__ == "__main__":
    main()
