#!/usr/bin/env python3
"""Find workflow steps that put the content of a file on a command line (docs/spec/release-and-ci.md §6).

    python3 tools/check_workflow_argv.py [workflow.yml ...]      (default: every file in .github/workflows)

Linux takes at most 128 KiB in one argument or one environment string (MAX_ARG_STRLEN), so a step like
`gh api -f content="$(base64 < file)"` works for years and fails with "Argument list too long" on the release where the file
has grown past 96 KiB. File content goes on stdin or by file name: `--input -`, `-F key=@file`, `--data @file`, `--rawfile`.

Every shell `run:` block is parsed, not searched: comments, quotes, line continuations, arrays, functions, heredocs, `bash -c`
and the Python in heredocs (PowerShell steps are only read line by line). The content is followed from where it is read (cat,
base64, `$(< file)`, git show, curl, open().read(), ...) through variables, arrays, pipes and functions to an argument or an
environment string of an external program. What prints one value or a few chosen fields (a hash, wc, cut, `sed -n 2p`,
`jq -r .name`) counts as small. A block it cannot parse is reported.

This is the second line behind the publish steps that tools/test_check_workflow_argv.py runs for real. Not followed: scripts a
step calls and what they or other programs print (perl, node, yq, tar, a nested `bash -c`), `${{ }}` and $GITHUB_OUTPUT, the
text of eval and `su -c`, `mapfile`, `set -a`, `exec >> "$GITHUB_ENV"`, long selections (`head -n 5000`, `grep -A`, `cut -c1-`),
lines joined by way of a second variable or after `if [ -z "$B" ]; then B="$l"` (`B+=` is followed), a variable or "$@" in the
head of a `for`, and in Python lines of `for line in file`, `json.load`, `*args`, os.environ and the output of a command that is not
written out in the call. The other way round, `$(cat VERSION)` is reported however short the file is.
"""

from __future__ import annotations

import ast
import dataclasses
import json
import pathlib
import re
import subprocess
import sys

WORKFLOWS = pathlib.Path(__file__).resolve().parent.parent / ".github" / "workflows"

# Real steps that may keep what the scan reports: (workflow file, job, step name) -> why the value cannot grow.
# An entry whose step reports nothing any more fails the check, so take it out with the step.
ALLOWED: dict[tuple[str, str, str], str] = {}

ADVICE = (
    "pass it on stdin (--input -) or by file name (-F key=@file, --data @file, --rawfile); a value that is always short: "
    "read one line of it (head -n 1), or list the step in ALLOWED of tools/check_workflow_argv.py"
)
LATER = f"the environment of every later step; {ADVICE}"


class ScanError(ValueError):
    """The text is not something this scanner can parse."""


@dataclasses.dataclass(frozen=True)
class Finding:
    workflow: str
    job: str
    step: str
    line: int  # in the run block
    message: str

    def __str__(self) -> str:
        return f"{self.workflow}: job {self.job}, step {self.step!r}, line {self.line} of its script: {self.message}"


# ---- Shell syntax ----


@dataclasses.dataclass
class Word:
    line: int
    text: str = ""  # quotes removed, every expansion replaced by one NUL
    parts: list = dataclasses.field(default_factory=list)  # ("sub", pipelines), ("proc", pipelines) or ("var", name)
    array: list | None = None  # the elements of NAME=(...)
    quoted: list = dataclasses.field(default_factory=list)  # those of `parts` inside "...": what they expand to is not split


@dataclasses.dataclass
class Command:
    line: int
    words: list = dataclasses.field(default_factory=list)
    assigns: list = dataclasses.field(default_factory=list)  # NAME=word before (or without) a program
    stdin_file: bool = False
    here: Word | None = None  # a here-string, or a heredoc's body
    out: Word | None = None  # where stdout is redirected to
    body: list | None = None  # the pipelines of a compound command or a function
    func: str | None = None  # the function this defines
    loop: bool = False


CLOSER = {"if": "fi", "while": "done", "until": "done", "for": "done", "select": "done", "case": "esac", "{": "}"}
NOISE = {"then", "elif", "else", "do", "!", "time"}
KEYWORD_RE = re.compile(r"(?:[{}!]|[a-z]+)(?=[\s;&|()<>]|$)")
FUNCTION_RE = re.compile(r"(?:function[ \t]+([\w.:-]+)[ \t]*(?:\([ \t]*\))?|([\w.:-]+)[ \t]*\([ \t]*\))")
REDIRECT_RE = re.compile(r"(\d*|&)(<<<|<<-?|<>|<&|>>|>&|>\||<(?!\()|>(?!\())")
ASSIGN_RE = re.compile(r"([A-Za-z_]\w*)(?:\[[^\]]*\])?\+?=")
PARAM_RE = re.compile(r"[A-Za-z_]\w*|\d+|[@*#?$!-]")


class Shell:
    """A parser for the part of the shell language that workflow steps use. Lines count from `line`."""

    def __init__(self, text: str, line: int = 1):
        self.s, self.i, self.first = text, 0, line
        self.pending: list = []  # heredocs whose body starts at the next newline

    def parse(self) -> list:
        return self.pipelines("")

    def line(self) -> int:
        return self.first + self.s.count("\n", 0, self.i)

    def at(self, text: str) -> bool:
        return self.s.startswith(text, self.i)

    def error(self, what: str) -> ScanError:
        return ScanError(f"line {self.line()}: {what}")

    def gap(self, newlines: bool) -> None:
        """Skip blanks, line continuations and comments; with `newlines`, also newlines (and the heredocs they start)."""
        while self.i < len(self.s):
            if self.at("\\\n"):
                self.i += 2
            elif self.s[self.i] in " \t\r" or (newlines and self.s[self.i] == "\n"):
                self.i += 1
                if self.s[self.i - 1] == "\n":
                    self.heredocs()
            elif self.s[self.i] == "#":
                end = self.s.find("\n", self.i)
                self.i = len(self.s) if end < 0 else end
            else:
                return

    def heredocs(self) -> None:
        for command, delimiter, tabs, literal in self.pending:
            line, body = self.line(), []
            while True:
                if self.i >= len(self.s):
                    raise self.error(f"no end of the heredoc {delimiter}")
                end = self.s.find("\n", self.i)
                end = len(self.s) if end < 0 else end
                text = self.s[self.i : end]
                self.i = min(end + 1, len(self.s))
                text = text.lstrip("\t") if tabs else text
                if text == delimiter:
                    break
                body.append(text)
            command.here = Word(line, "\n".join(body))
            if not literal:
                command.here = Word(line)
                Shell("\n".join(body), line).quoted(command.here, "")
        self.pending = []

    def keyword(self) -> str:
        m = KEYWORD_RE.match(self.s, self.i)
        return m[0] if m else ""

    def pipelines(self, end: str) -> list:
        """The pipelines (lists of commands) up to `end`: "" for the end of the text, ")" or a closing keyword."""
        out, pipe = [], []
        pattern = end == "esac"  # where a case pattern can start, with an optional ( of its own
        while True:
            self.gap(newlines=True)
            if self.i >= len(self.s):
                if end:
                    raise self.error(f"missing {end}")
                return out
            c, word = self.s[self.i], self.keyword()
            if c == ")":
                self.i += 1
                if end == ")":
                    return out
                if end != "esac":  # there it ends a pattern
                    raise self.error("unexpected )")
                pattern = False
            elif c in ";&|" or (c == "(" and pattern):
                pattern = pattern or (end == "esac" and (self.at(";;") or self.at(";&")))
                self.i += 1
            elif end and word == end:
                self.i += len(word)
                return out
            elif word in NOISE:
                self.i += len(word)
            else:
                pipe.append(self.command())
                self.gap(newlines=False)
                if self.at("|") and not self.at("||"):
                    self.i += 2 if self.at("|&") else 1
                else:
                    out.append(pipe)
                    pipe = []

    def command(self) -> Command:
        command, word = Command(self.line()), self.keyword()
        function = FUNCTION_RE.match(self.s, self.i) if word == "function" or word not in CLOSER else None
        if function:
            self.i = function.end()
            self.gap(newlines=True)
            command.func, command.body = function[1] or function[2], self.command().body
            return command
        if self.at("(("):
            self.arithmetic()
            command.body = []
        elif self.at("("):
            self.i += 1
            command.body = self.pipelines(")")
        elif word in CLOSER:
            command.loop = CLOSER[word] == "done"
            self.i += len(word)
            self.gap(newlines=False)
            if self.at("((") and word == "for":
                self.arithmetic()
            elif word in ("for", "select", "case"):
                while self.i < len(self.s) and self.s[self.i] not in ";\n":
                    command.words.append(self.word())
                    self.gap(newlines=False)
                    if word == "case" and command.words[-1].text == "in":
                        break
            command.body = self.pipelines(CLOSER[word])
        test = False  # inside [[ ]], where < > ( ) | & are operators of the test
        while True:
            self.gap(newlines=test)
            c = self.s[self.i : self.i + 1]
            if test and not c:
                raise self.error("missing ]]")
            if test and self.at("]]"):
                self.i += 2
                test = False
                continue
            if not c or (not test and (c in "\n;|)" or (c == "&" and not self.at("&>")))):
                return command
            redirect = None if test else REDIRECT_RE.match(self.s, self.i)
            if redirect:
                self.redirect(command, redirect)
                continue
            if command.body is not None or (c == "(" and not test):
                raise self.error(f"unexpected {c}")
            word = self.word(test)
            test = test or (word.text == "[[" and not command.words)
            if not command.words and ASSIGN_RE.match(word.text):
                command.assigns.append(word)
            else:
                command.words.append(word)

    def redirect(self, command: Command, m: re.Match) -> None:
        self.i = m.end()
        self.gap(newlines=False)
        start = self.i
        target = self.word()
        if m[2] in ("<<", "<<-"):
            literal = any(q in self.s[start : self.i] for q in "'\"\\")
            self.pending.append((command, target.text, m[2] == "<<-", literal))
        elif m[2] == "<<<":
            command.here = target
        elif m[2] == "<" and m[1] in ("", "0"):
            if target.parts and target.parts[0][0] == "proc":  # < <(list) reads what list prints, like <<< "$(list)"
                command.here = Word(target.line, target.text, [("sub", target.parts[0][1])])
            else:
                command.stdin_file = target.text != "/dev/null"
        elif m[2][0] == ">" and m[1] in ("", "1", "&") and target.text not in ("1", "/dev/stdout"):
            command.out = target

    def arithmetic(self) -> None:
        """Skip a balanced ((...)); the cursor is on its first parenthesis."""
        depth = 0
        while self.i < len(self.s):
            depth += {"(": 1, ")": -1}.get(self.s[self.i], 0)
            self.i += 1
            if depth == 0:
                return
        raise self.error("missing ))")

    def word(self, test: bool = False) -> Word:
        word, start = Word(self.line()), self.i
        while self.i < len(self.s) and not self.s[self.i].isspace():
            c = self.s[self.i]
            if not test and (self.at("<(") or self.at(">(")):
                self.i += 2
                word.parts.append(("proc", self.pipelines(")")))
                word.text += "\0"
            elif not test and c == "(" and (m := ASSIGN_RE.match(word.text)) and m.end() == len(word.text):
                self.i += 1
                word.array = self.array()
            elif not test and c in ";&|()<>":
                break
            elif c == "\\":
                word.text += self.s[self.i + 1 : self.i + 2].strip("\n")
                self.i += 2
            elif c == "'":
                end = self.s.find("'", self.i + 1)
                if end < 0:
                    raise self.error("missing '")
                word.text += self.s[self.i + 1 : end]
                self.i = end + 1
            elif c == '"':
                self.i += 1
                known = len(word.parts)
                self.quoted(word, '"')
                word.quoted += word.parts[known:]
            elif c in "$`":
                self.expansion(word)
            else:
                word.text += c
                self.i += 1
        if self.i == start:
            raise self.error("expected a word")
        return word

    def array(self) -> list:
        words = []
        while True:
            self.gap(newlines=True)
            if self.at(")"):
                self.i += 1
                return words
            words.append(self.word())

    def quoted(self, word: Word, end: str) -> None:
        """Text in which only expansions count, up to `end` ('"', the `}` of a ${...}, or "" for the end of a heredoc)."""
        escapes = {'"': '$`"\\\n', "": "$`\\\n"}.get(end)  # before any other character the backslash stays
        while self.i < len(self.s):
            c = self.s[self.i]
            if end and c == end:
                self.i += 1
                return
            if c == "\\":
                escaped = self.s[self.i + 1 : self.i + 2]
                word.text += escaped.strip("\n") if escapes is None or escaped in escapes else c + escaped
                self.i += 2
            elif c in "$`":
                self.expansion(word)
            elif c == '"' and end == "}":
                self.i += 1
                self.quoted(word, '"')
            else:
                word.text += c
                self.i += 1
        if end:
            raise self.error(f"missing {end}")

    def expansion(self, word: Word) -> None:
        if self.at("`"):
            m = re.compile(r"`((?:[^`\\]|\\.)*)`", re.S).match(self.s, self.i)
            if not m:
                raise self.error("missing `")
            word.parts.append(("sub", Shell(re.sub(r"\\([`$\\])", r"\1", m[1]), self.line()).parse()))
            self.i = m.end()
        elif self.at("$(("):
            self.i += 1
            self.arithmetic()
        elif self.at("$("):
            self.i += 2
            word.parts.append(("sub", self.pipelines(")")))
        elif self.at("${"):
            self.parameter(word)
        elif self.at("$'"):
            m = re.compile(r"\$'(?:[^'\\]|\\.)*'", re.S).match(self.s, self.i)
            if not m:
                raise self.error("missing '")
            self.i = m.end()
        elif m := PARAM_RE.match(self.s, self.i + 1):
            # $CONTENT is a name, $12 is $1 and a 2
            name = m[0][0] if m[0].isdigit() else m[0]
            word.parts.append(("var", name))
            self.i += 1 + len(name)
        else:
            word.text += "$"
            self.i += 1
            return
        word.text += "\0"

    def parameter(self, word: Word) -> None:
        """${NAME}, ${NAME[@]}, ${NAME:-word} ... A length, a list of keys or a slice of fixed length is small."""
        self.i += 2
        small = self.at("#") and not self.at("#}") or self.at("!")
        self.i += 1 if small else 0
        name = PARAM_RE.match(self.s, self.i)
        if not name:
            raise self.error("a ${...} this scanner does not know")
        self.i = name.end()
        rest = Word(self.line())
        self.quoted(rest, "}")
        operator = re.sub(r"^\[[^\]]*\]", "", rest.text)
        if not small and not re.match(r":?\+|:\s*-?\d+\s*:\s*\d+$", operator):
            word.parts.append(("var", name[0]))
        word.parts += rest.parts


# ---- Where file content goes in a shell script ----

BUILTINS = set(
    ". : [ [[ alias bg bind break builtin caller cd compgen complete continue declare dirs disown echo enable eval exit export "
    "false fc fg getopts hash help history jobs kill let local logout mapfile popd printf pushd pwd read readarray readonly return "
    "set shift shopt source suspend test times trap true type typeset ulimit umask unalias unset wait".split()
)
DECLARE = {"export", "declare", "typeset", "local", "readonly"}
# Print what they read, whole or re-encoded; every operand that is not a number is a file.
COPIERS = set("cat tac nl rev base64 base32 xxd od hexdump gzip zcat bzip2 xz zstd fold fmt paste sort uniq iconv expand pr".split())
# Print one short value or a few fields, whatever the size of the input.
SMALL = set(
    "sha1sum sha224sum sha256sum sha384sum sha512sum shasum b2sum md5 md5sum cksum wc cut stat basename dirname date mktemp uname "
    "expr seq du true false".split()
)
SHELLS = {"bash", "sh", "dash", "zsh"}
# Options whose value is the next word, so that word is no file.
VALUED = dict.fromkeys(("awk", "gawk", "mawk"), "-F -v -f") | {"sed": "-e -f", "paste": "-d -sd", "sort": "-k -t -o -S -T", "iconv": "-f -t"}
# Run the program named after their options; here the options whose value is the next word.
WRAPPERS = {
    "sudo": "-u -g -h -p -C -D -R -T -U -r -t --user --group",
    "env": "-u -C --unset --chdir",
    "timeout": "-k -s --kill-after --signal",
    "nice": "-n --adjustment",
    "ionice": "-c -n",
    "stdbuf": "-i -o -e",
    "nohup": "",
    "setsid": "",
}
INHERITED = "inherited"  # stdin with content that belongs to a surrounding loop, group or function; a program may leave it alone
LISTS = {"--name-only", "--name-status", "--numstat", "--stat", "--shortstat", "--quiet", "--no-patch", "-s"}  # git: not the content


def option(args: list, *names: str) -> str | None:
    """The value of the first option in `args` (texts) that is one of `names`: `-q X`, `--jq X` or `--jq=X`."""
    for i, a in enumerate(args):
        for name in names:
            if a == name:
                return args[i + 1] if i + 1 < len(args) else ""
            if name.startswith("--") and a.startswith(name + "="):
                return a[len(name) + 1 :]
    return None


def flag(args: list, letter: str) -> bool:
    """Whether a cluster of one-letter options in `args` (`-rn`) has `letter`."""
    return any(re.fullmatch(r"-[A-Za-z]+", a) and letter in a for a in args)


def unwrapped(texts: list) -> int:
    """The index in a command line of the program that does the work: of cat in `sudo -u root timeout 60 cat f`."""
    i = 0
    while (wrapper := pathlib.PurePosixPath(texts[i]).name) in WRAPPERS:
        valued, j = WRAPPERS[wrapper].split(), i + 1
        while j < len(texts) and (texts[j].startswith("-") or (wrapper in ("sudo", "env") and re.match(r"\w+=", texts[j]))):
            letters = texts[j][1:] if re.match(r"-[^-]", texts[j]) else ""  # not of --user or LANG=C
            rest = next((letters[i + 1 :] for i, c in enumerate(letters) if f"-{c}" in valued), None)  # -nu root, but -uroot
            j += 2 if rest == "" or texts[j] in valued else 1
        j += wrapper == "timeout"  # its first operand is the time
        if j >= len(texts):
            break
        i = j
    return i


def prints_content(name: str, args: list, stdin: bool | str) -> bool:
    """Whether a program prints content of unbounded size: of the files in `args`, or of `stdin` when that is content."""
    texts = [name, *args]
    start = unwrapped(texts)
    name, args = pathlib.PurePosixPath(texts[start]).name, texts[start + 1 :]
    valued = VALUED.get(name, "").split()
    operands = [a for i, a in enumerate(args) if not a.startswith("-") and not a.isdigit() and (i == 0 or args[i - 1] not in valued)]
    if name in COPIERS:
        return stdin or bool(operands)
    if name in SMALL:
        return False
    if name == "tr":
        return bool(stdin)
    if name == "sed":
        lines = flag(args, "n") and not any(re.search(r"[\d$/]\s*,\s*[\d$/+]", a) for a in args)  # not a range of lines
        return not lines and (stdin or len(operands) > (0 if flag(args, "e") else 1))
    if name in ("awk", "gawk", "mawk"):
        whole = any("print" not in a or re.search(r"\bprint\s*([;}]|$)|\bprintf?\b[^;}]*\$0", a) for a in operands[:1])
        return whole and (stdin or len(operands) > 1)
    if name in ("grep", "egrep", "fgrep"):
        return flag(args, "v") and not flag(args, "c") and not flag(args, "q") and (stdin or len(operands) > 1)
    if name in ("head", "tail"):
        most = r"-[nc] ?-\d" if name == "head" else r"(-[nc] ?|^)\+\d"  # all but the last N, or from line N on
        return bool(re.search(most, " ".join(args))) and (stdin or bool(operands))
    if name == "jq":
        whole = flag(args, "R") or flag(args, "s") or any(a in (".", "--raw-input", "--slurp", "--rawfile", "--slurpfile") for a in args)
        return whole and (stdin or len(operands) > 1)
    if name == "openssl":
        return args[:1] in (["base64"], ["enc"]) and (stdin or "-in" in args)
    if name == "git":
        while args and args[0].startswith("-"):  # git -C dir, git -c key=value
            args = args[2:] if args[0] in ("-C", "-c") else args[1:]
        verb, args = args[0] if args else "", args[1:]
        return (
            (verb in ("show", "diff") and not LISTS & set(args))
            or (verb == "cat-file" and not {"-t", "-s", "-e"} & set(args))
            or (verb == "log" and not any(re.fullmatch(r"-n?1|--max-count=1", a) for a in args) and option(args, "-n") != "1")
        )
    if name == "gh":
        query = option(args, "--jq", "-q")
        if args[:1] == ["api"] or args[1:2] == ["view"]:
            chosen = query if query is not None else option(args, "--json")
            text = r"(^|[.,])(body|content|text)\b(?!\.| *\| *(contains|test|length))"  # .content, not .content.sha
            return chosen is None or bool(re.search(text + r"|@base64|^[.\0]$", chosen))
        return args[1:2] == ["diff"] or option(args, "-O", "--output") == "-"
    if name == "curl":
        args = [a for a in args if not a.startswith("-X")]  # -XPOST has no -O in it
        return not (flag(args, "o") or flag(args, "O") or flag(args, "I") or option(args, "--output") is not None)
    if name == "wget":
        return any(re.fullmatch(r"-\w*O-?", a) for a in args)
    return stdin is True


class ShellScan:
    """Follow file content through one script. `findings` gets (line, message); `programs` the external programs it names."""

    def __init__(self, text: str, line: int = 1):
        self.script = Shell(text, line).parse()
        self.content: set = set()  # variables that hold file content; (function, name) for a local one
        self.locals: set = set()  # (function, name)
        self.lines: dict = {}  # id of a loop's body -> variables that `read` fills in it with one line of file content after the other
        self.fresh: dict = {}  # id of a loop's body -> variables that are set to something new in it, or in a loop inside it
        self.read_in: dict = {}  # the same, by `read` only
        self.loops: list = []  # the loops around the command being visited, by that id
        self.printed: set = set()  # the `lines` of the loops around the command whose output is being asked for
        self.fed: set = set()  # functions that are called with file content on stdin
        self.params: dict = {}  # function -> the numbers of its positional parameters that hold file content
        self.functions: dict = {}
        self.calling: list = []
        self.findings: list = []
        self.programs: set = set()
        size = None
        while size != (size := self.size()):
            self.findings = []
            self.walk(self.script, None)

    def size(self) -> tuple:
        known = (self.content, self.locals, self.functions, self.fed, self.params, *self.params.values(), self.lines, *self.lines.values())
        return tuple(map(len, known))

    def variable(self, name: str, func: str | None) -> str | tuple:
        return (func, name) if (func, name) in self.locals else name

    def report(self, line: int, message: str) -> None:
        if (line, message) not in self.findings:
            self.findings.append((line, message))

    def walk(self, pipelines: list, func: str | None, stdin: bool | str = False) -> None:
        for pipe in pipelines:
            piped = stdin
            for command in pipe:
                self.visit(command, func, piped)
                piped = self.output(command, func, piped)

    def holds(self, word: Word, func: str | None, stdin: bool | str) -> bool:
        """Whether a word expands to file content; `stdin` is that of the shell, which $(cat) reads."""
        if word.array is not None:
            return any(self.holds(w, func, stdin) for w in word.array)
        params = self.params.get(func, set())
        for kind, value in word.parts:
            if kind == "sub" and self.outputs(value, func, INHERITED if stdin else False):
                return True
            if kind == "var" and (self.variable(value, func) in self.content or value in params or (value in "@*" and params)):
                return True
        return False

    def collects(self, word: Word, func: str | None) -> bool:
        """text+="$line" or text="$text$line" in the loop that reads the lines, or in a function that such a loop can call: the
        file in one string. In an array they stay apart, and a variable that is set or read anew for each line has one line in it."""
        names = {v for k, v in word.parts if k == "var"}
        m = re.match(r"(\w+)(\+?)=", word.text)
        if word.array is not None or not m:
            return False
        if not (m[2] or m[1] in names):
            self.renew(m[1])
            return False
        anew = self.read_in if m[2] else self.fresh  # after a reset under some condition, += still collects
        if any(names & self.lines.get(loop, set()) and m[1] not in anew.get(loop, ()) for loop in self.loops):
            return True
        if func:  # called from the loop, perhaps: names of its own aside
            own = {v for loop in self.loops for v in self.fresh.get(loop, ())} | {v for f, v in self.locals if f == func}
            return any(names & lines - own for lines in self.lines.values())
        return False

    def renew(self, name: str) -> None:
        for loop in self.loops:
            self.fresh.setdefault(loop, set()).add(name)

    def stdin(self, command: Command, func: str | None, piped: bool | str) -> bool | str:
        if command.here:
            return self.holds(command.here, func, piped)
        return command.stdin_file or piped

    def body_stdin(self, command: Command, func: str | None, piped: bool | str) -> bool | str:
        """What the commands in a compound command find on stdin. In a loop `read` takes it, and most others leave it alone."""
        stdin = self.stdin(command, func, piped)
        return INHERITED if stdin and command.loop else stdin

    def visit(self, command: Command, func: str | None, piped: bool | str) -> None:
        for word in [*command.words, *command.assigns, *filter(None, (command.here, command.out))]:
            for inner in [word, *(word.array or [])]:
                for kind, value in inner.parts:
                    if kind != "var":
                        self.walk(value, func, INHERITED if piped else False)
        if command.func:
            self.functions[command.func] = command.body
            self.walk(command.body, command.func, INHERITED if command.func in self.fed else False)
            return
        if command.body is not None:
            self.loops += [id(command.body)] * command.loop
            if command.loop and command.words:  # for NAME in ...
                self.renew(command.words[0].text)
                # In one piece from "$(cat f)". Unquoted it comes word by word, and so may the elements of an array or of "$@".
                whole = [part for w in command.words[1:] for part in w.quoted if part[0] == "sub"]
                if self.holds(Word(command.line, parts=whole), func, piped):
                    self.content.add(self.variable(command.words[0].text, func))
            self.walk(command.body, func, self.body_stdin(command, func, piped))
            if command.loop:
                self.loops.pop()
        if self.is_env(command.out) and self.output(dataclasses.replace(command, out=None), func, piped):
            self.report(command.line, f"file content goes to $GITHUB_ENV, {LATER}")
        if command.body is not None:
            return
        name, words = self.program(command)
        large = [w for w in words if self.holds(w, func, piped)]
        assigned = [w for w in command.assigns if self.holds(w, func, piped) or self.collects(w, func)]
        label = self.show(command.words[0]) if "\0" in name else name
        if not name:
            self.content.update(self.variable(ASSIGN_RE.match(w.text)[1], func) for w in assigned)
        elif name in self.functions:
            self.params.setdefault(name, set()).update(str(i) for i, w in enumerate(words, 1) if w in large)
            if self.stdin(command, func, piped):
                self.fed.add(name)
        elif name in BUILTINS:
            self.builtin(name, command, words, large, func, piped)
        else:
            if re.fullmatch(r"[\w.+-]+", name):
                self.programs.add(name)
            for w in assigned:
                self.report(w.line, f"{label} gets file content in its environment ({self.show(w)}); {ADVICE}")
            for w in large:
                self.report(w.line, f"{label} gets file content as an argument ({self.show(w)}); {ADVICE}")
            if name == "xargs" and self.stdin(command, func, piped):
                self.report(command.line, f"xargs turns file content into arguments; {ADVICE}")
            texts = [name, *(w.text for w in words)]
            if pathlib.PurePosixPath(texts[unwrapped(texts)]).name == "tee" and any(map(self.is_env, words)) and self.stdin(command, func, piped):
                self.report(command.line, f"tee writes file content to $GITHUB_ENV, {LATER}")
            self.nested(name, command, words)

    @staticmethod
    def is_env(word: Word | None) -> bool:
        return word is not None and ("var", "GITHUB_ENV") in word.parts

    def builtin(self, name: str, command: Command, words: list, large: list, func: str | None, piped: bool | str) -> None:
        texts = [w.text for w in words]
        if name in DECLARE:
            if func and name != "export":
                self.locals.update((func, re.split(r"\+?=", w.text)[0]) for w in words)
            self.content.update(self.variable(m[1], func) for w in large if (m := ASSIGN_RE.match(w.text)))
            for w in words:
                if w not in large and (m := re.match(r"(\w+)=", w.text)) and ("var", m[1]) not in w.parts:
                    self.renew(m[1])
            if name == "export" or (name in ("declare", "typeset") and flag(texts, "x")):
                for w in words:
                    if w in large or self.variable(w.text, func) in self.content:
                        self.report(w.line, f"{name} puts file content in the environment of every later program ({self.show(w)}); {ADVICE}")
        elif name == "printf" and large and texts[:1] == ["-v"]:
            self.content.add(self.variable(texts[1], func))
        elif name == "read":
            names = [t for t in texts if re.fullmatch(r"[A-Za-z_]\w*", t)]
            for name in names:
                self.renew(name)
                for loop in self.loops:
                    self.read_in.setdefault(loop, set()).add(name)
            if not self.stdin(command, func, piped):
                return
            if self.loops and not command.here and not command.stdin_file:
                self.lines.setdefault(self.loops[-1], set()).update(names)
            if flag(texts, "d"):  # read -d '': up to the end, not one line
                self.content.update(self.variable(t, func) for t in names)
        elif name == "set" and large:  # set -- "$@" -f content=...: the positional parameters
            start = texts.index("--") + 1 if "--" in texts else 0
            self.params.setdefault(func, set()).update(str(i) for i, w in enumerate(words[start:], 1) if w in large)

    def nested(self, name: str, command: Command, words: list) -> None:
        """Scripts inside the script: `bash -c '...'` (also after docker run), a heredoc for bash, Python."""
        argv = [Word(command.line, name), *words]
        texts = [pathlib.PurePosixPath(w.text).name if "\n" not in w.text else w.text for w in argv]
        for i, text in enumerate(texts):
            if text not in SHELLS:
                continue
            for j in range(i + 1, len(argv)):
                if re.fullmatch(r"-[a-z]*c", argv[j].text) and j + 1 < len(argv):
                    self.merge(ShellScan(argv[j + 1].text.replace("\0", "_"), argv[j + 1].line))
                    break
                if re.fullmatch(r"-[A-Za-z]*s[A-Za-z]*|/dev/stdin", argv[j].text):
                    self.here_script(command)
                    break
                if not re.match(r"[-+]", argv[j].text) and not re.fullmatch(r"[-+][A-Za-z]*[oO]", argv[j - 1].text):  # -o pipefail
                    break
            else:
                self.here_script(command)
        source = self.python(name, command, words)
        if source:
            self.findings += [f for f in PythonScan(*source).findings if f not in self.findings]

    def here_script(self, command: Command) -> None:
        if command.here:
            self.merge(ShellScan(command.here.text.replace("\0", "_"), command.here.line))

    def merge(self, other: "ShellScan") -> None:
        self.findings += [f for f in other.findings if f not in self.findings]
        self.programs |= other.programs

    @staticmethod
    def python(name: str, command: Command, words: list) -> tuple | None:
        """The program text (and its line) of `python3 -c '...'` or `python3 - <<'PY'`, also after sudo or docker run."""
        argv = [Word(command.line, name), *words]
        for start, word in enumerate(argv):
            if not re.fullmatch(r"(.*/)?python[\d.]*", word.text, re.S):
                continue
            source = command.here
            for i in range(start + 1, len(argv)):
                text = argv[i].text
                if re.fullmatch(r"-[A-Za-z]*c", text) and i + 1 < len(argv):
                    source = argv[i + 1]
                    break
                if text in ("-", "/dev/stdin"):
                    break
                if not text.startswith("-") and not re.fullmatch(r"-[A-Za-z]*[XW]", argv[i - 1].text):  # -X utf8
                    source = None
                    break
            if source:
                return source.text.replace("\0", "_"), source.line
        return None

    @staticmethod
    def program(command: Command) -> tuple:
        """The name of the program a simple command runs ("" for assignments only) and its argument words; for "$@" and other
        names that are not in the text, a name with NULs, and the word itself among the arguments."""
        words = list(command.words)
        while len(words) > 1 and words[0].text in ("command", "exec", "builtin") and not words[1].text.startswith("-"):
            words.pop(0)
        if not words:
            return "", []
        text = words[0].text
        name = pathlib.PurePosixPath(text).name
        if text.startswith("\0"):
            return text, words
        return text if name != text and name in BUILTINS else name, words[1:]  # /usr/bin/printf is no builtin

    @staticmethod
    def show(word: Word) -> str:
        """The word as the message quotes it: `content=$(...)`, `$ARGS`."""
        names = iter("$" + value if kind == "var" else "$(...)" for kind, value in word.parts)
        text = re.sub("\0", lambda _: next(names, "..."), word.text)
        return text if len(text) <= 60 else text[:57] + "..."

    def outputs(self, pipelines: list, func: str | None, stdin: bool | str) -> bool:
        """Whether any of the pipelines prints file content."""
        for pipe in pipelines:
            piped = stdin
            for command in pipe:
                piped = self.output(command, func, piped)
            if piped is True:
                return True
        return False

    def output(self, command: Command, func: str | None, piped: bool | str) -> bool:
        if command.func or command.out:
            return False
        stdin = self.stdin(command, func, piped)
        if command.body is not None:
            around, self.printed = self.printed, self.printed | self.lines.get(id(command.body), set())
            try:
                return self.outputs(command.body, func, self.body_stdin(command, func, piped))
            finally:
                self.printed = around
        name, words = self.program(command)
        if not name:
            return command.stdin_file  # $(< file)
        if name in self.functions:
            if name in self.calling:
                return False
            self.calling.append(name)
            try:
                return self.outputs(self.functions[name], name, stdin)
            finally:
                self.calling.pop()
        if name in ("echo", "printf"):
            return any(self.holds(w, func, piped) or any(k == "var" and v in self.printed for k, v in w.parts) for w in words)
        if name in BUILTINS:
            return False
        source = self.python(name, command, words)
        if source:
            return PythonScan(*source).prints
        return bool(prints_content(name, [w.text for w in words], stdin))


# ---- The same for Python in a heredoc ----


class PythonScan:
    """`findings` as in ShellScan; `prints` is whether the program writes file content to stdout."""

    READS = {"read", "read_text", "read_bytes", "readlines"}
    SMALL = {"len", "hexdigest", "digest", "bool", "int", "float", "exists", "isfile", "getsize", "stat", "match", "fullmatch", "search"}
    PARSES = {"json.load", "json.loads", "yaml.safe_load", "tomllib.load", "tomllib.loads", "plistlib.load", "plistlib.loads"}
    RUNS = re.compile(r"(subprocess\.(run|call|check_call|check_output|Popen|getoutput)|os\.(system|popen|exec\w+|spawn\w+|posix_spawnp?))")

    def __init__(self, text: str, line: int = 1):
        try:
            tree = ast.parse(text)
        except SyntaxError as exc:
            raise ScanError(f"line {line + (exc.lineno or 1) - 1}: Python in the step does not parse: {exc.msg}") from exc
        self.nodes = list(ast.walk(tree))
        self.content: set = set()
        self.output: set = set()  # names with the output of a command: content as a whole, but not one field or one item of it
        self.modules: dict = {}  # local name -> what it was imported as
        for n in self.nodes:
            if isinstance(n, ast.Import):
                self.modules.update({a.asname or a.name: a.name for a in n.names})
            elif isinstance(n, ast.ImportFrom):
                self.modules.update({a.asname or a.name: f"{n.module}.{a.name}" for a in n.names})
        self.functions = {n.name: n for n in self.nodes if isinstance(n, ast.FunctionDef)}
        self.calling: list = []
        size = None
        while size != (size := (len(self.content), len(self.output))):
            for n in self.nodes:
                self.bind(n)
        self.findings, self.prints = [], False
        for n in self.nodes:
            if not isinstance(n, ast.Call):
                continue
            name = self.name(n.func)
            if self.RUNS.fullmatch(name) and any(self.holds(a) for a in [*(n.args if name.startswith("os.") else n.args[:2]), *(k.value for k in n.keywords if k.arg in ("args", "env"))]):
                self.findings.append((line + n.lineno - 1, f"{name} gets file content as an argument; {ADVICE}"))
            if name in ("print", "json.dump", "sys.stdout.write", "sys.stdout.buffer.write") and any(map(self.holds, n.args)):
                self.prints = True

    def name(self, node: ast.AST) -> str:
        if isinstance(node, ast.Attribute):
            return f"{self.name(node.value)}.{node.attr}"
        return self.modules.get(node.id, node.id) if isinstance(node, ast.Name) else "?"

    def bind(self, node: ast.AST) -> None:
        """Mark the names this statement gives file content to."""
        if isinstance(node, (ast.Assign, ast.AnnAssign, ast.AugAssign, ast.NamedExpr, ast.For)):
            value = node.iter if isinstance(node, ast.For) else node.value
            for target in node.targets if isinstance(node, ast.Assign) else [node.target]:
                while isinstance(target, ast.Subscript):  # payload["content"] = ...
                    target = target.value
                self.mark([n.id for n in ast.walk(target) if isinstance(n, ast.Name)], value, item=isinstance(node, ast.For))
        elif isinstance(node, ast.Call):
            if isinstance(node.func, ast.Attribute) and node.func.attr in ("append", "extend", "insert", "update"):
                if isinstance(node.func.value, ast.Name):
                    for a in node.args:
                        self.mark([node.func.value.id], a)
            elif isinstance(node.func, ast.Name) and node.func.id in self.functions:
                params = self.functions[node.func.id].args.args
                for name, value in [*((p.arg, a) for p, a in zip(params, node.args)), *((k.arg, k.value) for k in node.keywords if k.arg)]:
                    self.mark([name], value)

    def mark(self, names: list, value: ast.AST | None, item: bool = False) -> None:
        if self.holds(value, output=False):
            self.content.update(names)
        elif not item and self.holds(value):
            self.output.update(names)

    def holds(self, node: ast.AST | None, output: bool = True) -> bool:
        """Whether an expression has file content in it; with `output`, also what a command printed."""
        if isinstance(node, ast.Name):
            return node.id in self.content or (output and node.id in self.output)
        if isinstance(node, (ast.Constant, ast.Compare, ast.Lambda)) or (isinstance(node, ast.Attribute) and node.attr == "returncode"):
            return False
        if isinstance(node, ast.Subscript) and isinstance(node.slice, ast.Slice) and isinstance(node.slice.upper, ast.Constant):
            return False
        if isinstance(node, ast.Subscript) and re.fullmatch(r"-?\d+", ast.unparse(node.slice)):
            whole = isinstance(node.value, ast.Call) and getattr(node.value.func, "attr", "") == "communicate"  # (stdout, stderr)
            output = output and whole  # else one line of it
        if isinstance(node, ast.Call):
            name = node.func.attr if isinstance(node.func, ast.Attribute) else getattr(node.func, "id", "")
            if name in self.SMALL:
                return False
            if self.RUNS.fullmatch(self.name(node.func)):
                return output and self.captures(self.name(node.func), node)
            output = output and self.name(node.func) not in self.PARSES
            if isinstance(node.func, ast.Attribute) and name in self.READS:
                return True
            if name in self.functions and name not in self.calling:
                self.calling.append(name)
                try:
                    if any(isinstance(n, ast.Return) and self.holds(n.value, output) for n in ast.walk(self.functions[name])):
                        return True
                finally:
                    self.calling.pop()
        return node is not None and any(self.holds(n, output) for n in ast.iter_child_nodes(node))

    def captures(self, name: str, node: ast.Call) -> bool:
        """Whether a call hands back file content that the command written in it prints: check_output(["git", "show", ...])."""
        keywords = {k.arg: k.value for k in node.keywords}
        command = node.args[0] if node.args else keywords.get("args")
        if name.rpartition(".")[2] not in ("run", "check_output", "Popen", "getoutput", "popen"):
            return False
        if isinstance(command, ast.Constant) and isinstance(command.value, str):
            scan = ShellScan(command.value)
            return scan.outputs(scan.script, None, False)
        if not isinstance(command, (ast.List, ast.Tuple)) or not command.elts:
            return False
        argv = [e.value if isinstance(e, ast.Constant) and isinstance(e.value, str) else "\0" for e in command.elts]
        return bool(prints_content(argv[0], argv[1:], self.holds(keywords.get("input"))))


# ---- PowerShell ----

PS_READ_RE = re.compile(r"\bGet-Content\b|\bReadAll(?:Text|Bytes|Lines)\b|\bToBase64String\b", re.I)
PS_COMMENT_RE = re.compile(r"""("(?:[^"`]|`.)*"|'[^']*')|(?:^|(?<=\s))#.*""")  # a string, or a comment after the strings
PS_SMALL_RE = re.compile(r"\bGet-FileHash\b|\.(?:Length|Count)\b|\s-(?:not)?match\s", re.I)
# With one of those on the line, only a variable or a read as it is counts: not in the expression itself, piped on, split or compared.
PS_REDUCED_RE = re.compile(r"\bGet-FileHash\b[^|;]*|\((?:[^()]|\([^()]*\))*\)\.(?:Length|Count)\b|(?:\$\{?\w+\}?\s+|\((?:[^()]|\([^()]*\))*\)\s*)?-(?:not)?match\s+\S+", re.I)
PS_WHOLE_RE = re.compile(r"\$\{?(\w+)\}?(?![\w.\[}]|\s*\||\s*-(?:(?:not)?(?:match|like|contains)|i?split|i?replace|eq|ne)\b)", re.I)
PS_WHOLE_READ_RE = re.compile(r"\bGet-Content\b[^|;)]*(?:$|\)(?!\s*\||[.\[]))|\b(?:ReadAll(?:Text|Bytes|Lines)|ToBase64String)\(", re.I)
PS_PROGRAM_RE = re.compile(r"(?:^|[;|{(=&])\s*(gh|git|curl|jq|python3?|node|cargo|docker|az|aws)(?:\.exe)?\s+(.*)", re.I)
PS_ASSIGN_RE = re.compile(r"\s*(?:\[[\w.\[\]]+\]\s*)?\$(\w+)\s*\+?=\s*(.*)")


def scan_powershell(text: str) -> list:
    """Line by line, not parsed: a program from PS_PROGRAM_RE that gets a file's content, directly or by variable."""
    findings, content = [], set()
    text = re.sub(r"<#.*?#>", lambda m: "\n" * m[0].count("\n"), text, flags=re.S)
    text = re.sub(r"`\n", " \x01", text)  # joined, and still counted

    def holds(part: str) -> bool:
        if PS_SMALL_RE.search(part):
            rest = PS_REDUCED_RE.sub(" ", part)
            return bool(PS_WHOLE_READ_RE.search(rest)) or any(v.lower() in content for v in PS_WHOLE_RE.findall(rest))
        return bool(PS_READ_RE.search(part)) or any(v.lower() in content for v in re.findall(r"\$\{?(\w+)", part))

    for _ in range(2):  # a loop can read a variable above the line that fills it
        findings, line = [], 1
        for raw in text.split("\n"):
            code = PS_COMMENT_RE.sub(lambda m: m[1] or "", raw)
            for part in code.split(";"):
                program, assign = PS_PROGRAM_RE.search(part), PS_ASSIGN_RE.match(part)
                if program and holds(program[2]):
                    findings.append((line, f"{program[1]} gets file content as an argument; {ADVICE}"))
                elif assign and holds(assign[2]):
                    content.add(assign[1].lower())
            line += 1 + raw.count("\x01")
    return findings


# ---- Workflows ----


def scan_script(text: str, shell: str = "bash") -> list:
    """[(line, message)] for one run block."""
    text = re.sub(r"\$\{\{.*?\}\}", lambda m: re.sub(r"[^\n]", "_", m[0]), text, flags=re.S)
    kind = pathlib.PurePosixPath(shell.split()[0]).name
    if kind in SHELLS:
        return ShellScan(text).findings
    if kind in ("pwsh", "powershell"):
        return scan_powershell(text)
    if kind == "python":
        return PythonScan(text).findings
    raise ScanError(f"no scanner for shell: {shell}")


def load_yaml(path: pathlib.Path) -> dict:
    try:
        import yaml  # type: ignore

        return yaml.safe_load(path.read_text(encoding="utf-8"))
    except ModuleNotFoundError:
        script = "puts JSON.generate(YAML.load_file(ARGV[0]))"
        try:
            proc = subprocess.run(["ruby", "-ryaml", "-rjson", "-e", script, str(path)], check=True, capture_output=True, text=True)
        except FileNotFoundError as exc:
            raise RuntimeError(f"{path}: reading a workflow needs PyYAML or ruby on PATH") from exc
        return json.loads(proc.stdout)


def run_blocks(path: pathlib.Path):
    """(job, step name, shell, script) of every run block; the shell is the step's, the job's, the workflow's or the runner's default."""
    workflow = load_yaml(path)
    default = ((workflow.get("defaults") or {}).get("run") or {}).get("shell")
    for job_id, job in workflow["jobs"].items():
        job_default = ((job.get("defaults") or {}).get("run") or {}).get("shell") or default
        runner = "pwsh" if "windows" in str(job.get("runs-on")).lower() else "bash"
        for number, step in enumerate(job.get("steps") or [], 1):
            if "run" in step:
                yield job_id, str(step.get("name") or step.get("id") or f"step {number}"), step.get("shell") or job_default or runner, step["run"]


def scan_workflow(path: pathlib.Path) -> list[Finding]:
    findings = []
    for job, step, shell, script in run_blocks(path):
        try:
            found = scan_script(script, shell)
        except ScanError as exc:
            found = [(0, f"cannot be scanned: {exc}")]
        findings += [Finding(path.name, job, step, line, message) for line, message in found]
    return findings


def check_workflows(paths: list[pathlib.Path], allowed: dict | None = None) -> list[str]:
    """What is wrong, as text: findings that `allowed` does not cover, and entries of `allowed` that cover nothing."""
    allowed = ALLOWED if allowed is None else allowed
    findings = [f for path in paths for f in scan_workflow(path)]
    used = {(f.workflow, f.job, f.step) for f in findings}
    names = {path.name for path in paths}
    stale = [key for key in allowed if key[0] in names and key not in used]
    return [str(f) for f in findings if (f.workflow, f.job, f.step) not in allowed] + [
        f"{workflow}: job {job}, step {step!r} is in ALLOWED but reports nothing; take the entry out" for workflow, job, step in stale
    ]


def main(argv: list[str]) -> int:
    paths = [pathlib.Path(a) for a in argv] or sorted([*WORKFLOWS.glob("*.yml"), *WORKFLOWS.glob("*.yaml")])
    problems = check_workflows(paths)
    for problem in problems:
        print(problem, file=sys.stderr)
    if not paths or problems:
        return 1
    print(f"no file content on a command line in {sum(1 for p in paths for _ in run_blocks(p))} run blocks of {len(paths)} workflows")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
