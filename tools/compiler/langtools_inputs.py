"""Select self-contained compile actions from the OpenJDK 25 javac tests."""

import hashlib
import re
import shutil
import tarfile
import tempfile
import urllib.request
from dataclasses import dataclass
from pathlib import Path

TAG = "jdk-25+36"
URL = "https://codeload.github.com/openjdk/jdk/tar.gz/refs/tags/jdk-25%2B36"
SHA256 = "b54e6d4316c1b396d46cbce47924d65ae0d7ecd2cd54817cfc39fd9020434635"
PREFIX = "jdk-jdk-25-36/test/langtools/tools/javac/"


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def extract(cache, dest):
    archive = cache / f"{TAG}.tar.gz"
    if not archive.exists():
        with tempfile.TemporaryDirectory(dir=cache) as temp:
            partial = Path(temp) / archive.name
            with (
                urllib.request.urlopen(URL, timeout=120) as response,
                partial.open("wb") as output,
            ):
                shutil.copyfileobj(response, output)
            if digest(partial) != SHA256:
                raise RuntimeError(
                    "unexpected SHA-256 for downloaded OpenJDK archive"
                )
            partial.replace(archive)
    if digest(archive) != SHA256:
        raise RuntimeError(f"corrupt OpenJDK archive: {archive}")
    # Never unpack arbitrary entries, links, file modes or jtreg actions.
    with tarfile.open(archive, "r|gz") as tar:
        for member in tar:
            if not member.isfile() or not member.name.startswith(PREFIX):
                continue
            relative = Path(member.name.removeprefix(PREFIX))
            if (
                relative.suffix not in (".java", ".out")
                and relative.name != "TEST.properties"
            ):
                continue
            if relative.is_absolute() or ".." in relative.parts:
                raise RuntimeError(f"invalid archive member {relative}")
            target = dest / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            with tar.extractfile(member) as source, target.open("xb") as output:
                shutil.copyfileobj(source, output)


@dataclass(frozen=True)
class Test:
    # A jtreg description need not be one of the files it compiles.
    path: str
    sources: tuple[str, ...]
    # First error's basename, line, column and key from the upstream .out.
    diagnostic: tuple[str, str, str, str] | None = None


def configured(root, relative):
    return any(
        (root / p / "TEST.properties").exists() for p in relative.parents
    )


def multi_sources(root, path, names):
    # Accept only explicit descendants. No options, response files, shell
    # expansion or implicit source lookup. Preserve javac's argument order.
    if not 2 <= len(names) <= 32:
        return "outside multi-source action size"
    if not all(
        re.fullmatch(r"(?:[\w$][\w$.-]*/)*[\w$][\w$.-]*\.java", name)
        for name in names
    ):
        return "other compile options or source paths"
    files = [path.parent / name for name in names]
    # -XDrawDiagnostics and jtreg .out files identify files by basename.
    if len({f.name for f in files}) != len(files):
        return "duplicate or ambiguous source names"
    base = path.parent.resolve()
    for file in files:
        if not file.is_file() or not file.resolve().is_relative_to(base):
            raise RuntimeError(f"missing or external compile input {file}")
        if configured(root, file.relative_to(root)):
            return "directory-specific jtreg configuration"
    return tuple(f.relative_to(root).as_posix() for f in files)


def main_test(relative, path, header):
    # A bare @test defaults to a main action. Some tests request an
    # explicit build of the same source before that action.
    actions = [
        body.split() if kind == "run" else ["compile", *body.split()]
        for kind, body in re.findall(
            r"^@(compile|run)(.*?)(?=^@|\Z)", header, re.MULTILINE | re.DOTALL
        )
    ]
    if actions:
        if actions[0] == ["compile", path.name]:
            actions.pop(0)
        if actions not in (
            [["main", path.stem]],
            [["main/othervm", path.stem]],
        ):
            return "other jtreg actions"
    return Test(relative, (relative,))


def select(root, path, suite):
    relative = path.relative_to(root).as_posix()
    try:
        text = path.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        return "other encoding"
    headers = [
        comment
        for comment in re.findall(r"/\*(.*?)\*/", text, re.DOTALL)
        if re.search(r"@test\b", comment)
    ]
    if not headers:
        return "no jtreg test header"
    if len(headers) != 1 or len(re.findall(r"@test\b", headers[0])) != 1:
        return "multiple test descriptions"
    if configured(root, Path(relative)):
        return "directory-specific jtreg configuration"
    header = re.sub(r"(?m)^[ \t]*\*?[ \t]*", "", headers[0])
    tags = re.findall(r"(?m)^@(\w+)", header)
    other = set(tags) - {"test", "author", "summary", "bug", "compile"}
    if suite == "main":
        other.discard("run")
    if other:
        return "additional jtreg directives: " + ", ".join(sorted(other))
    if suite == "main":
        return main_test(relative, path, header)
    if tags.count("compile") != 1:
        return (
            "no compile directive"
            if "compile" not in tags
            else "multiple compile actions"
        )
    action = re.search(
        r"^@compile(.*?)(?=^@|\Z)", header, re.MULTILINE | re.DOTALL
    )[1]
    negative = re.fullmatch(
        r"/fail/ref=([\w.$-]+\.out)\s+(.+)", action.strip(), re.DOTALL
    )
    if negative:
        names = negative[2].split()
        if names.count("-XDrawDiagnostics") != 1:
            return "other compile options, files or expectations"
        names.remove("-XDrawDiagnostics")
    elif action[:1].isspace():
        names = action.split()
    else:
        return "other compile options, files or expectations"
    if suite == "multi":
        sources = multi_sources(root, path, names)
        if isinstance(sources, str):
            return sources
    elif names == [path.name]:
        sources = (relative,)
    else:
        return "other compile options, files or expectations"
    if not negative:
        return Test(relative, sources)
    ref = path.with_name(negative[1])
    if not ref.is_file():
        raise RuntimeError(f"missing negative test reference {ref}")
    first = re.search(
        r"(?m)^(.+?\.java):(\d+):(\d+): compiler\.err\.([\w.-]+)",
        ref.read_text(encoding="utf-8"),
    )
    if first is None or first[1] not in {Path(s).name for s in sources}:
        return "no primary diagnostic for these sources"
    return Test(relative, sources, first.groups())


def inventory(root, suite):
    tests, excluded = [], {}
    paths = sorted(root.rglob("*.java"))
    if len(paths) != 5554:
        raise RuntimeError(
            f"incomplete javac source archive: {len(paths)} files"
        )
    for path in paths:
        case = select(root, path, suite)
        if isinstance(case, Test):
            tests.append(case)
        else:
            excluded[path.relative_to(root).as_posix()] = case
    expected = {"compile": 1517, "main": 508, "multi": 30}[suite]
    if len(tests) != expected:
        raise RuntimeError(
            f"expected {expected} {suite} tests, found {len(tests)}"
        )
    return tests, excluded
