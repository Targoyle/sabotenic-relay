import ast
import tokenize
from pathlib import Path

import pytest

TOOLS = Path(__file__).resolve().parents[1]
SOURCES = sorted(TOOLS.rglob("*.py"))


def comment_lines(path: Path) -> list[int]:
    with tokenize.open(path) as source:
        return [
            token.start[0]
            for token in tokenize.generate_tokens(source.readline)
            if token.type == tokenize.COMMENT
            and not (token.start == (1, 0) and token.string.startswith("#!"))
        ]


def bare_string_lines(path: Path) -> list[int]:
    return [
        node.lineno
        for node in ast.walk(ast.parse(path.read_bytes()))
        if isinstance(node, ast.Expr)
        and isinstance(node.value, ast.Constant)
        and isinstance(node.value.value, str)
    ]


@pytest.mark.parametrize("path", SOURCES, ids=lambda path: path.relative_to(TOOLS).as_posix())
def test_source_has_no_comments_or_docstrings(path: Path):
    assert comment_lines(path) == []
    assert bare_string_lines(path) == []
