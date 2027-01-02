"""Argument-aware C/C++ call checks for the Stage 1 scanner.

A name match alone is useless in C: ``memcpy`` and ``printf`` are everywhere.
Each check reads the call's arguments and stays silent when they are safe on
their face (a literal format, a constant size, a literal source string).

Works on text only: no preprocessing, types or build. Comments and literal
contents are blanked first, so neither can fake or hide a call. Input is
attacker-controlled, so every search is bounded.

``sandbox/tools/scanner/src/c_sinks.rs`` is the Rust twin. Both must reproduce
``sandbox/tools/scanner/fixtures/c_family_cases.json``.
"""

from __future__ import annotations

import re
from typing import NamedTuple

C_FAMILY_EXTS = frozenset({".c", ".cc", ".cpp", ".cxx", ".h", ".hh", ".hpp", ".hxx", ".m", ".mm"})

MEM_COPY = "mem_copy"
FORMAT_STRING = "format_string"
ALLOC_SIZE = "alloc_size"
OS_EXEC = "os_exec"

_MAX_CALL_CHARS = 1000
_MAX_UNCLOSED_RAW_STRINGS = 16
_MAX_DECLARATION_CHARS = 200
_WS = " \t\n\r\f\v"

# Function -> index of the argument each check reads.
_STRING_COPY = {
    "strcpy": 1,
    "strcat": 1,
    "stpcpy": 1,
    "wcscpy": 1,
    "wcscat": 1,
    "lstrcpyA": 1,
    "lstrcpyW": 1,
    "lstrcatA": 1,
    "lstrcatW": 1,
}
_SIZED_COPY = {
    "memcpy": 2,
    "memmove": 2,
    "wmemcpy": 2,
    "strncpy": 2,
    "strncat": 2,
    "CopyMemory": 2,
    "RtlCopyMemory": 2,
    "copy_from_user": 2,
    "__copy_from_user": 2,
}
_FORMAT = {
    "printf": 0,
    "wprintf": 0,
    "printk": 0,
    "fprintf": 1,
    "fwprintf": 1,
    "dprintf": 1,
    "syslog": 1,
    "asprintf": 1,
    "sprintf": 1,
    "wsprintfA": 1,
    "wsprintfW": 1,
    "snprintf": 2,
    "swprintf": 2,
}
_UNSIZED_PRINT = frozenset({"sprintf", "wsprintfA", "wsprintfW"})
_SCAN = {"scanf": 0, "fscanf": 1, "sscanf": 1}
_ALLOC = {
    "malloc": 0,
    "xmalloc": 0,
    "g_malloc": 0,
    "kmalloc": 0,
    "kzalloc": 0,
    "vmalloc": 0,
    "kvmalloc": 0,
    "realloc": 1,
    "xrealloc": 1,
    "LocalAlloc": 1,
    "GlobalAlloc": 1,
    "ExAllocatePoolWithTag": 1,
    "ExAllocatePool2": 1,
    "HeapAlloc": 2,
    "HeapReAlloc": 3,
}
_STACK_ALLOC = frozenset({"alloca", "_alloca", "__builtin_alloca"})
_COMMAND = frozenset({"system", "popen", "_popen", "_wsystem", "_wpopen", "WinExec"})

_NAMES = sorted(
    {
        "gets",
        "vsprintf",
        *_STRING_COPY,
        *_SIZED_COPY,
        *_FORMAT,
        *_SCAN,
        *_ALLOC,
        *_STACK_ALLOC,
        *_COMMAND,
    }
)
_CALL = re.compile(r"\b(" + "|".join(_NAMES) + r")\b\s*\(", re.ASCII)
_TOKEN = re.compile(r"""//|/\*|\b(?:u8|u|U|L)?R"|"|'""", re.ASCII)
_RAW_DELIMITER = re.compile(r"""[^()\\\s"]{0,16}\(""", re.ASCII)
_STRING_REST = re.compile(r'(?:\\.|[^"\\\n])*"?', re.DOTALL)
_CHAR_REST = re.compile(r"(?:\\.|[^'\\\n])*'?", re.DOTALL)
_DIRECTIVE = re.compile(r"^[ \t]*#[ \t]*([a-z]*)(?:[^\n]*\\\n)*[^\n]*", re.MULTILINE)
_SIZEOF = re.compile(r"\bsizeof\b\s*(\()?", re.ASCII)
_CAST = re.compile(r"\(\s*[A-Za-z_][\w\s]*(?:\*[\s*]*)?\)(\s*[\w(])", re.ASCII)
_OPERAND = re.compile(r"[\w.*>\[\]-]*", re.ASCII)
_TRAILING_NAME = re.compile(r"\w*", re.ASCII)
_TRAILING_WORDS = re.compile(r"[\w\s*]*", re.ASCII)
_WORD = re.compile(r"\w+", re.ASCII)
_CONST_STRING = re.compile(r"\b(?:const\s+char|char\s+const)\s+(\w+)\s*\[[^\]\n]*\]\s*=", re.ASCII)
_PRINT_SPEC = re.compile(r"%[-+ #0']*(?:\d+|\*)?(\.(?:\d+|\*)?)?[hlLqjztw]*(.)", re.DOTALL)
_SCAN_SPEC = re.compile(r"%(\*)?(\d+)?(m)?[hlLqjzt]*(.)", re.DOTALL)

# A call can follow these words; after any other word it is a declaration.
_STATEMENT_WORDS = frozenset(
    {"return", "else", "do", "case", "throw", "and", "or", "not", "co_return", "co_yield"}
)


class CHit(NamedTuple):
    kind: str
    weight: float
    offset: int


def _blank(text: str) -> str:
    return re.sub(r"[^\n]", " ", text)


def _mask(text: str) -> str:
    """``text`` with comments, literal contents and directives blanked.

    Offsets are unchanged. ``#define`` bodies stay, since macros wrap risky
    calls; the newline ending one becomes ``;`` so it closes the statement.
    """
    out: list[str] = []
    pos = 0
    unclosed = 0
    while token := _TOKEN.search(text, pos):
        start, body = token.span()
        kind = token.group()
        out.append(text[pos:start])
        if kind == "//":
            end = text.find("\n", body)
            end = len(text) if end < 0 else end
            out.append(" " * (end - start))
        elif kind == "/*":
            end = text.find("*/", body)
            end = len(text) if end < 0 else end + 2
            out.append(_blank(text[start:end]))
        elif kind == "'":
            if start and text[start - 1] in "0123456789abcdefABCDEF":
                end = body  # C++ digit separator: 1'000
                out.append(" ")
            else:
                rest = _CHAR_REST.match(text, body)
                end = rest.end() if rest else body
                out.append("'" + _blank(text[body:end]))
        else:
            end = None
            # Each unclosed raw string costs a search to the end of the file.
            if kind.endswith('R"') and unclosed < _MAX_UNCLOSED_RAW_STRINGS:
                end = _raw_string_end(text, body)
                unclosed += end is None
            if end is None:
                rest = _STRING_REST.match(text, body)
                end = rest.end() if rest else body
            closed = end > body and text[end - 1] == '"'
            inner_end = end - 1 if closed else end
            out.append(kind + _blank(text[body:inner_end]) + ('"' if closed else ""))
        pos = end
    out.append(text[pos:])
    masked = "".join(out)

    pieces: list[str] = []
    pos = 0
    for directive in _DIRECTIVE.finditer(masked):
        start, end = directive.span()
        pieces.append(masked[pos:start])
        if directive.group(1) == "define":
            pieces.append(masked[start:end])
            if end < len(masked):
                pieces.append(";")
                end += 1
        else:
            pieces.append(_blank(masked[start:end]))
        pos = end
    pieces.append(masked[pos:])
    return "".join(pieces)


def _raw_string_end(text: str, body: int) -> int | None:
    opening = _RAW_DELIMITER.match(text, body)
    if opening is None:
        return None
    close = ")" + text[body : opening.end() - 1] + '"'
    found = text.find(close, opening.end())
    return None if found < 0 else found + len(close)


def _is_plain_call(masked: str, start: int) -> bool:
    """Whether the name at ``start`` is called, not declared or a member."""
    # Reversed, so matching backwards from the name stays linear.
    before = masked[max(0, start - _MAX_DECLARATION_CHARS) : start][::-1].lstrip(_WS)
    if before.startswith((".", ">-")):
        return False
    if before.startswith("::"):
        scope = _TRAILING_NAME.match(before[2:].lstrip(_WS))
        return scope is None or scope.group()[::-1] in {"", "std"}
    words = _TRAILING_WORDS.match(before)
    names = _WORD.findall(words.group()[::-1]) if words else []
    return not names or any(name in _STATEMENT_WORDS for name in names)


def _arguments(masked: str, opening: int) -> list[tuple[int, int]] | None:
    """Spans of the arguments after the ``(`` at ``opening``."""
    spans: list[tuple[int, int]] = []
    depth = 0
    start = opening + 1
    for index in range(opening, min(len(masked), opening + _MAX_CALL_CHARS)):
        char = masked[index]
        if char in "([{":
            depth += 1
        elif char in ")]}":
            depth -= 1
            if depth == 0:
                if spans or masked[start:index].strip(_WS):
                    spans.append((start, index))
                return spans
        elif char == "," and depth == 1:
            spans.append((start, index))
            start = index + 1
    return None


def _size_expression(size: str) -> str:
    """``size`` with each ``sizeof`` replaced by ``1`` and casts removed."""
    out: list[str] = []
    pos = 0
    while found := _SIZEOF.search(size, pos):
        out.append(size[pos : found.start()] + "1")
        end = found.end()
        if found.group(1):
            depth = 1
            while end < len(size) and depth:
                depth += {"(": 1, ")": -1}.get(size[end], 0)
                end += 1
        else:
            operand = _OPERAND.match(size, end)
            end = operand.end() if operand else end
        pos = end
    out.append(size[pos:])
    return _CAST.sub(r" \1", "".join(out))


def _is_constant(expression: str) -> bool:
    """Only numbers and CAPITALIZED macro names."""
    return all(
        word[0].isdigit() or not any("a" <= char <= "z" for char in word)
        for word in _WORD.findall(expression)
    )


def _has_binary(expression: str, operator: str) -> bool:
    for index, char in enumerate(expression):
        if char != operator:
            continue
        before = expression[:index].rstrip(_WS)[-1:]
        after = expression[index + 1 :].lstrip(_WS)[:1]
        if not (before.isalnum() or (before and before in "_)]")):
            continue
        if after and after not in ")>-":
            return True
    return False


def _has_unbounded_string(fmt: str) -> bool:
    return any(
        spec.group(2) in {"s", "S"} and spec.group(1) is None for spec in _PRINT_SPEC.finditer(fmt)
    )


def _has_unbounded_input(fmt: str) -> bool:
    return any(
        spec.group(4) in {"s", "S", "["} and not any(spec.group(1, 2, 3))
        for spec in _SCAN_SPEC.finditer(fmt)
    )


def _squeeze(text: str) -> str:
    return "".join(char for char in text if char not in _WS)


def _check_format(args: list[str], index: int) -> tuple[str, float] | None:
    if _is_fixed(args[index]):
        return None
    # Extra arguments mean a format was intended, usually a logging wrapper.
    return FORMAT_STRING, 0.80 if len(args) == index + 1 else 0.60


def _is_fixed(arg: str) -> bool:
    return '"' in arg or _is_constant(arg)


def _check_sized_copy(name: str, args: list[str]) -> tuple[str, float] | None:
    destination, source, size = args[0], args[1], args[2]
    target = _squeeze(destination)
    if name == "strncat" and _squeeze(size) in {f"sizeof({target})", f"sizeof{target}"}:
        return MEM_COPY, 0.70  # the limit is the space left, not the whole buffer
    expression = _size_expression(size)
    if _is_constant(expression):
        return None
    if f"strlen({_squeeze(source)})" in _squeeze(size) or _has_binary(expression, "*"):
        return MEM_COPY, 0.50
    return MEM_COPY, 0.45 if _has_binary(expression, "-") else 0.40


def _judge(name: str, args: list[str], original: list[str]) -> tuple[str, float] | None:
    """The sink kind and weight for a call, or ``None`` if it looks safe.

    ``args`` have literal contents blanked; ``original`` are as written.
    """
    count = len(args)
    if name == "gets":
        return (MEM_COPY, 0.95) if count == 1 else None
    if name == "vsprintf":
        return (MEM_COPY, 0.60) if count > 1 else None
    if name in _STRING_COPY:
        index = _STRING_COPY[name]
        return None if count <= index or _is_fixed(args[index]) else (MEM_COPY, 0.75)
    if name in _SIZED_COPY:
        return _check_sized_copy(name, args) if count > _SIZED_COPY[name] else None
    if name in _SCAN:
        index = _SCAN[name]
        if count <= index:
            return None
        if '"' in args[index]:
            return (MEM_COPY, 0.75) if _has_unbounded_input(original[index]) else None
        return _check_format(args, index)
    if name in _FORMAT:
        index = _FORMAT[name]
        if count <= index:
            return None
        if name in _UNSIZED_PRINT and '"' in args[index]:
            return (MEM_COPY, 0.65) if _has_unbounded_string(original[index]) else None
        return _check_format(args, index)
    if name in _COMMAND:
        return None if count < 1 or _is_fixed(args[0]) else (OS_EXEC, 0.85)
    index = 0 if name in _STACK_ALLOC else _ALLOC[name]
    if count <= index:
        return None
    expression = _size_expression(args[index])
    if _is_constant(expression):
        return None
    if name in _STACK_ALLOC:
        return ALLOC_SIZE, 0.60
    return (ALLOC_SIZE, 0.45) if _has_binary(expression, "*") else None


def find_c_sinks(text: str) -> list[CHit]:
    """Suspicious C/C++ calls in ``text``, in source order."""
    masked = _mask(text)
    constants = set(_CONST_STRING.findall(masked))
    hits: list[CHit] = []
    for call in _CALL.finditer(masked):
        if not _is_plain_call(masked, call.start()):
            continue
        spans = _arguments(masked, call.end() - 1)
        if spans is None:
            continue
        args = [masked[start:end].strip(_WS) for start, end in spans]
        found = _judge(
            call.group(1),
            # A constant string's name is as safe as the literal it holds.
            ['""' if arg in constants else arg for arg in args],
            [text[start:end] for start, end in spans],
        )
        if found:
            hits.append(CHit(found[0], found[1], call.start()))
    return hits
