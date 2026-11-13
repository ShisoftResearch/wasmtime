#!/usr/bin/env python3
"""Check counted WAT loop operations against the Rust JSON count formulas.

No compiler/runtime invocation. This verifies operation accounting, not Wasm
validation or execution; those are covered by the parent's build/smoke matrix.
"""
import ast
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parent
wat = re.sub(r";;[^\n]*", "", (ROOT / "fixtures/read.wat").read_text())
tokens = iter(re.findall(r'\(|\)|"[^"\\]*(?:\\.[^"\\]*)*"|[^\s()]+', wat))


def parse():
    result = []
    for token in tokens:
        if token == "(":
            result.append(parse())
        elif token == ")":
            return result
        else:
            result.append(token)
    return result


module, = parse()
assert module[0] == "module"
exports = {
    child[1][1].strip('"'): child
    for child in module[1:]
    if isinstance(child, list) and child[0] == "tfunc"
    and isinstance(child[1], list) and child[1][0] == "export"
}
fields = ["struct_scalar", "struct_reference", "array_scalar", "array_reference",
          "cast_read", "cast_write", "tglobal_get", "global_get", "struct_set", "array_len"]


def walk(node, n, scale, result):
    if not isinstance(node, list) or not node:
        return
    op = node[0]
    if op == "loop":
        assert node[1] == "$read", "unexpected loop in focused export"
        scale *= n
    key = None
    if op == "tstruct.get":
        key = "struct_reference" if node[1:3] == ["$Parent", "0"] else "struct_scalar"
    elif op == "tarray.get":
        key = "array_reference" if node[1] == "$Parents" else "array_scalar"
    else:
        key = {"tref.cast_read": "cast_read", "tref.cast_write": "cast_write",
               "tglobal.get": "tglobal_get", "global.get": "global_get",
               "tstruct.set": "struct_set", "tarray.len": "array_len"}.get(op)
    if key:
        result[fields.index(key)] += scale
    for child in node[1:]:
        walk(child, n, scale, result)


def number(expr, n):
    if isinstance(expr, ast.Constant) and type(expr.value) is int:
        return expr.value
    if isinstance(expr, ast.Name) and expr.id == "n":
        return n
    if isinstance(expr, ast.BinOp) and isinstance(expr.op, (ast.Add, ast.Mult)):
        a, b = number(expr.left, n), number(expr.right, n)
        return a + b if isinstance(expr.op, ast.Add) else a * b
    raise AssertionError(ast.dump(expr))


rust = (ROOT / "src/main.rs").read_text().split("fn counts(", 1)[1].split("let per =", 1)[0]
checked = []
for arm, formula in re.findall(r'((?:"\w+"\s*(?:\|\s*)?)+)\s*=>\s*\(([^)]+)\)', rust):
    expressions = ast.parse("(" + formula + ")", mode="eval").body.elts
    assert len(expressions) == 9
    for case in re.findall(r'"(\w+)"', arm):
        for n in (1, 3, 64, 100001):
            actual = [0] * len(fields)
            walk(exports[case], n, 1, actual)
            expected = [number(expr, n) for expr in expressions] + [0]
            assert actual == expected, (case, n, dict(zip(fields, actual)), expected)
        checked.append(case)
assert len(checked) == 11, checked
print(json.dumps({"ok": True, "cases": checked,
                  "iterations_checked": [1, 3, 64, 100001],
                  "scope": "static WAT counts match Rust JSON formulas; not runtime validation"}))
