"""No workflow step may put the content of a file on a command line (docs/spec/release-and-ci.md §6).

Two halves: the scanner of tools/check_workflow_argv.py on samples and on every workflow, and the release steps that publish a
file, run for real with a file over 128 KiB behind programs that refuse an argument Linux would refuse.
"""

import base64
import hashlib
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import check_workflow_argv as argv_check  # noqa: E402

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
WORKFLOWS = sorted(argv_check.WORKFLOWS.glob("*.y*ml"))
RELEASE_YML = argv_check.WORKFLOWS / "release.yml"

# The lines that failed the v1.3.2 release, as they were ("Publish the appcast to main", and the same in the next step).
OLD_APPCAST = r"""
ARGS=(-X PUT "repos/$GITHUB_REPOSITORY/contents/appcast.xml" -f branch=main
      -f message="chore(release): appcast for $GITHUB_REF_NAME" -f content="$(base64 < "$F" | tr -d '\n')")
[ "$MAIN" = absent ] || ARGS+=(-f sha="$MAIN")
gh api "${ARGS[@]}" > /dev/null
"""
OLD_WINDOWS_UPDATE = OLD_APPCAST.replace("appcast.xml", "windows-update.txt").replace("appcast", "windows-update.txt")

# Each puts a file's content in an argument or in the environment of an external program, exactly once.
CAUGHT = {
    "v1.3.2 appcast": OLD_APPCAST,
    "v1.3.2 windows-update": OLD_WINDOWS_UPDATE,
    "directly": 'gh api -X PUT x -f content="$(base64 < f)"',
    "raw field": 'gh api x --raw-field content="$(cat f)"',
    "typed field": 'gh api x -F "content=$(< f)"',
    "field with =": 'gh api x --field=content="$(base64 -w0 f)"',
    "backticks": "gh api x -f content=`cat f`",
    "continued line": 'gh api x \\\n  -f branch=main \\\n  -f content="$(cat f)"',
    "after a comment": '# it\'s a comment with a " in it\ngh api x -f content="$(cat f)"',
    "variable": 'C=$(base64 -w0 "$F")\ngh api x -f content="$C"',
    "variable of a variable": 'A=$(cat f); B="{\\"x\\": \\"$A\\"}"\ncurl --data "$B" https://example.invalid',
    "variable set in a branch": 'if [ -f f ]; then C=$(cat f); else C=; fi\ngh api x -f content="${C}"',
    "variable with a default": 'gh api x -f content="${C:-$(cat f)}"',
    "array +=": 'ARGS=(-X PUT x)\nARGS+=(-f content="$(cat f)")\ngh api "${ARGS[@]}"',
    "array from a variable": 'C=$(cat f)\nA=(-f "content=$C")\ngh api "${A[@]}"',
    "curl": 'curl -d "$(cat f)" https://example.invalid',
    "jq --arg": 'jq -n --arg c "$(cat f)" \'{content: $c}\' | gh api x --input -',
    "jq prints the file": 'B=$(jq -n --rawfile c f \'{content: $c}\')\ngh api x -d "$B"',
    "jq -Rs": 'curl -d "{\\"body\\": $(jq -Rs . f)}" https://example.invalid',
    "git": 'git commit -m "$(cat notes.md)"',
    "read as root": 'gh api x -f content="$(sudo cat f)"',
    "lines of a loop": 'while IFS= read -r l; do B+="$l"; done < f\ngh release create v1 --notes "$B"',
    "curl -XPOST": 'R=$(curl -sS -XPOST -d @f https://example.invalid)\ngh api x -f body="$R"',
    "retry function": 'retry() { until "$@"; do sleep 1; done; }\nretry gh api x -f content="$(base64 -w0 f)"',
    "case pattern with (": 'case "$1" in (a|b) x ;; (c) gh api x -f content="$(cat f)" ;; esac',
    "git show": 'gh release create v1 --notes "$(git show HEAD:notes.md)"',
    "git log": 'gh release create v1 --notes "$(git log --format=%s v1..v2)"',
    "gh to gh": 'B=$(gh release view v1 --json body -q .body)\ngh release edit v2 --notes "$B"',
    "curl to gh": 'gh api x -f content="$(curl -fsSL https://example.invalid/f)"',
    "lines of a loop, B=$B$l": 'while IFS= read -r l; do B="$B$l"; done < f\ngh release create v1 --notes "$B"',
    "lines of a loop, for each file": 'for f in *.md; do B=""; while read -r l; do B="$B$l"; done < "$f"; gh release edit v1 --notes "$B"; done',
    "lines of a loop, for each line": 'while read -r t; do N="# $t"; while read -r l; do N="$N $l"; done < "$t"; gh x "$N"; done < f',
    "lines of a loop, onto a line": 'while read -r a; do while read -r b; do a+="$b"; done < "d/$a"; gh x "$a"; done < f',
    "lines of a loop, started over": 'while read -r l; do [ "$l" != --- ] || B=; B+="$l"; done < f\ngh release create v1 --notes "$B"',
    "lines of a loop, in a function": 'add() { B+="$l"; }\nwhile IFS= read -r l; do add; done < f\ngh release create v1 --notes "$B"',
    "lines of a loop, in a loop of a function": 'add() { for i in 1; do B+="$l"; done; }\nwhile read -r l; do add; done < f\ngh x "$B"',
    "lines a loop prints": 'B=$(while IFS= read -r l; do echo "- $l"; done < f)\ngh release create v1 --notes "$B"',
    "lines piped to a loop": 'cat f | while read -r l; do [ -z "$l" ] || printf "%s\\n" "$l"; done >> "$GITHUB_ENV"',
    "stdin of a function": 'put() { gh api x -f content="$(cat)"; }\nput < f',
    "stdin of a function, through tr": 'up() { C=$(tr -d "\\n"); gh api x -f content="$C"; }\nup < f',
    "stdin of a function, from a pipe": 'put() { local c; c=$(base64 -w0); gh api x -f content="$c"; }\ncat f | put',
    "stdin of a group": 'base64 -w0 f | { C=$(cat); gh api x -f content="$C"; }',
    "stdin of a loop": 'while gh api x -f content="$(cat)"; do break; done < f',
    "stdin of a group, inside $()": '{ ID=$(gh api x -f content="$(cat)" -q .id); } < f',
    "tee to $GITHUB_ENV": 'echo "NOTES=$(cat f)" | tee -a "$GITHUB_ENV"',
    "sudo tee to $GITHUB_ENV": 'cat f | sudo /usr/bin/tee -a "$GITHUB_ENV" > /dev/null',
    "read as a user": 'gh api x -f content="$(sudo -u root cat f)"',
    "read as a user, options joined": 'gh api x -f content="$(sudo -nu root -- cat f)"',
    "read as a user, option with its value": 'gh api x -f content="$(sudo -uroot cat f)"',
    "git show as a user": 'gh api x -f content="$(sudo -u ci git show HEAD:f)"',
    "read with a time limit": 'gh api x -f content="$(timeout -k 5 60 curl -fsSL https://example.invalid/f)"',
    "read with an environment": 'gh api x -f content="$(env -u A LC_ALL=C nice -n 5 cat f)"',
    "read with an environment, a value like an option": 'gh release edit v1 --notes "$(env TZ=UTC git log a..b)"',
    "read as root with an environment": 'gh api x -f content="$(sudo -u root LANG=C base64 -w0 f)"',
    "set --": 'set -- -X PUT x\nset -- "$@" -f content="$(cat f)"\ngh api "$@"',
    "set --, by number": 'set -- PUT "$(cat f)"\ngh api -X "$1" x -f content="$2"',
    "set -- in a function": 'put() { set -- x -f "content=$(cat f)"; gh api "$@"; }\nput',
    "python argument": 'python3 tool.py "$(cat f)"',
    "a program by path": '/usr/bin/printf %s "$(cat f)" | gh api x --input -',
    "sed prints the file": 'gh api x -f content="$(sed "s/a/b/" f)"',
    "a range of lines": 'gh release create v1 --notes "$(sed -n \'/^## v1/,/^## v0/p\' CHANGELOG.md)"',
    "awk prints the lines": 'gh api x -f content="$(awk \'{printf "%s\\\\n", $0}\' f)"',
    "from line 2 on": 'gh api x -f content="$(tail -n +2 f)"',
    "grouped": 'gh api x -f content="$( { echo head; cat f; } | tr -d "\\r")"',
    "loop": 'gh api x -f content="$(for f in a b; do cat "$f"; done)"',
    "a loop over the file as one word": 'for c in "$(cat f)"; do gh api x -f content="$c"; done',
    "redirected loop": 'C=; while IFS= read -r l; do C+="$l"; done < f; read -r -d "" D < f || true\ngh api x -f content="$D"',
    "function argument": 'put() { gh api "$1" -f content="$2"; }\nput x "$(cat f)"',
    "function output": 'body() { base64 < "$1"; }\ngh api x -f content="$(body f)"',
    "local variable": 'put() { local c; c=$(cat f); gh api x -f content="$c"; }\nput',
    "subshell": '(cd d && gh api x -f content="$(cat f)")',
    "in a pipeline": 'echo x | gh api x -f content="$(cat f)" | cat',
    "case": 'case "$1" in\n  a|b) gh api x -f content="$(cat f)" ;;\n  *) ;;\nesac',
    "inside $()": 'URL=$(gh api x -f content="$(cat f)" -q .url)',
    "environment": 'CONTENT="$(cat f)" node publish.js',
    "exported": 'export CONTENT="$(cat f)"\nnode publish.js',
    "exported later": 'CONTENT=$(cat f)\nexport CONTENT\nnode publish.js',
    "environment of later steps": 'echo "NOTES=$(cat f)" >> "$GITHUB_ENV"',
    "heredoc form of $GITHUB_ENV": '{ echo "N<<EOF"; cat f; echo EOF; } >> "$GITHUB_ENV"',
    "xargs": "base64 -w0 f | xargs -I{} gh api x -f content={}",
    "heredoc around the file": 'curl -d "$(cat <<EOF\n{"text": "$(cat f)"}\nEOF\n)" https://example.invalid',
    "bash -c": "docker run --rm image bash -euo pipefail -c 'gh api x -f content=\"$(cat f)\"'",
    "bash heredoc": "bash <<'EOF'\ngh api x -f content=\"$(cat f)\"\nEOF",
    "bash heredoc, options": "bash -euo pipefail <<'EOF'\ngh api x -f content=\"$(cat f)\"\nEOF",
    "bash heredoc, -O": "docker run -i image bash -e -O extglob <<'EOF'\ngh api x -f content=\"$(cat f)\"\nEOF",
    "bash heredoc, -s": "ssh host bash -es -- arg <<'EOF'\ngh api x -f content=\"$(cat f)\"\nEOF",
    "python heredoc, option with a value": "python3 -X utf8 -W ignore - <<'PY'\nimport subprocess\nsubprocess.run(['x', open('f').read()])\nPY",
    "python heredoc, sudo": "sudo -u root python3 - <<'PY'\nimport subprocess\nsubprocess.run(['x', open('f').read()])\nPY",
    "python heredoc, docker": "docker run -i image python3 <<'PY'\nimport subprocess\nsubprocess.run(['x', open('f').read()])\nPY",
    "python heredoc, venv": "\"$V/bin/python\" - <<'PY'\nimport subprocess\nsubprocess.run(['x', open('f').read()])\nPY",
    "python, os.execve": "python3 - <<'PY'\nimport os\nos.execve('x', ['x'], {'C': open('f').read()})\nPY",
    "python, os.spawnv": "python3 - <<'PY'\nimport os\nos.spawnv(os.P_WAIT, 'x', ['x', open('f').read()])\nPY",
    "python gets the output of git show": textwrap.dedent("""\
        python3 - <<'PY'
        import subprocess
        t = subprocess.check_output(["git", "show", "HEAD:f"], text=True)
        subprocess.run(["gh", "api", "x", "-f", "content=" + t])
        PY
        """),
    "python gets the output of a shell": textwrap.dedent("""\
        python3 - <<'PY'
        import subprocess
        r = subprocess.run("base64 -w0 f | cat", shell=True, capture_output=True, text=True)
        subprocess.run(["gh", "api", "x", "-f", "content=" + r.stdout])
        PY
        """),
    "python passes the output on": textwrap.dedent("""\
        python3 - <<'PY'
        import subprocess
        def put(text):
            body = {"content": text}
            subprocess.run(["gh", "api", "x", "-f", "content=" + body["content"]])
        out = subprocess.check_output(["cat", "f"], text=True)
        put(out.strip())
        PY
        """),
    "python talks to a program": textwrap.dedent("""\
        python3 - <<'PY'
        import subprocess
        out = subprocess.Popen(["cat", "f"], stdout=subprocess.PIPE).communicate()[0]
        subprocess.run(["gh", "api", "x", "-f", b"content=" + out])
        PY
        """),
    "python parses the file": textwrap.dedent("""\
        python3 - <<'PY'
        import json, subprocess
        d = json.loads(open("f").read())
        subprocess.run(["gh", "api", "x", "-f", "content=" + json.dumps(d)])
        PY
        """),
    "python gives a program the file on stdin": textwrap.dedent("""\
        python3 - <<'PY'
        import subprocess
        r = subprocess.run(["sudo", "-n", "base64"], input=open("f", "rb").read(), stdout=subprocess.PIPE)
        subprocess.run(["gh", "api", "x", "-f", b"content=" + r.stdout])
        PY
        """),
    "python -c encodes": 'gh api x -f content="$(python3 -c \'import base64; print(base64.b64encode(open("f", "rb").read()).decode())\')"',
    "python heredoc": textwrap.dedent("""\
        python3 - "$F" <<'PY'
        import base64, subprocess, sys
        with open(sys.argv[1], "rb") as fh:
            content = base64.b64encode(fh.read()).decode("ascii")
        cmd = ["gh", "api", "-X", "PUT", "x"]
        cmd += ["-f", f"content={content}"]
        subprocess.run(cmd, check=True)
        PY
        """),
    "python heredoc, functions": textwrap.dedent("""\
        python3 - <<'PY'
        from pathlib import Path
        from subprocess import check_call as call
        def body():
            return Path("f").read_text()
        def put(text):
            args = ["gh", "api", "x"]
            args.append("-fcontent=" + text)
            call(args)
        put(body())
        PY
        """),
}

# A line that must be reported whatever comes before it, by the first word of a step's shell; any other shell is bash.
BAD_LINE = dict.fromkeys(("pwsh", "powershell"), 'gh api x -f content="$(Get-Content -Raw f)"') | {
    "python": 'import subprocess; subprocess.run(["gh", "api", "x", "-f", "content=" + open("f").read()])',
    "bash": 'gh api x -f content="$(cat f)"',
}

# The accepted ways, values that are small whatever the file, and content that no external program gets.
ACCEPTED = {
    "v1.3.2 fixed": textwrap.dedent("""\
        python3 - "$F" "message" "$MAIN" <<'PY' \\
          | gh api -X PUT "repos/$GITHUB_REPOSITORY/contents/appcast.xml" --input - > /dev/null
        import base64, json, sys
        path, message, main_sha = sys.argv[1], sys.argv[2], sys.argv[3]
        with open(path, "rb") as fh:
            payload = {"message": message, "content": base64.b64encode(fh.read()).decode("ascii")}
        if main_sha != "absent":
            payload["sha"] = main_sha
        json.dump(payload, sys.stdout)
        PY
        """),
    "--input file": "gh api -X PUT x --input body.json",
    "-F key=@file": "gh api x -F content=@f -F other=@-  < f",
    "--data @file": "curl --data @f -d @- --data-binary @f https://example.invalid < f",
    "--rawfile": "jq -n --rawfile c f '{content: $c}' | gh api x --input -",
    "--notes-file": "gh release create v1 --notes-file docs/releases/v1.md",
    "stdin from a variable": 'C=$(cat f)\nprintf "%s" "$C" | gh api x --input -\ngh api x --input - <<< "$C"',
    "stdin from a heredoc": 'gh api x --input - <<EOF\n{"content": "$(base64 < f)"}\nEOF',
    "blob SHA": 'SHA=$(git hash-object f)\ngh api x -f sha="$SHA" -f old="$(git rev-parse HEAD:f)"',
    "hash": 'gh api x -f sha="$(shasum -a 256 f | cut -d " " -f 1)" -f md5="$(cat f | md5sum)"',
    "size": 'gh api x -F size="$(wc -c < f)" -F n="$(stat -c %s f)"',
    "one line": 'gh api x -f v="$(sed -n 2p f)" -f w="$(cat f | head -n 1)" -f x="$(tail -1 f)"',
    "fields": 'sha=$(cut -d " " -f 1 f.sha256)\nscripts/render.sh "$sha" "$(jq -r .name f)" "$(awk \'NF {print $1; exit}\' f)"',
    "length": 'C=$(cat f)\ngh api x -F size="${#C}" -f start="${C:0:80}" -f has="${C:+yes}"',
    "one commit": 'gh api x -f t="$(git log -1 --format=%ct HEAD)" -f s="$(git show -s --format=%s)"',
    "changed files": 'shellcheck $(git diff --name-only a b) $(git show --name-status b)\ngit diff --numstat a b | xargs -n 3 echo',
    "values of options": 'F=$(printf "%s\\n" a b | paste -sd , -)\ncargo test --features "$F" $(git tag | sort -k 1,1 | iconv -f utf-8)',
    "lines kept apart": 'while read -r l; do A+=(-f "$l"); N+=x; done < f\ngh api x "${A[@]}" -f n="$N"',
    "a field next to the content": 'S=$(gh api -X PUT x --input f --jq .content.sha)\ngh api y -f sha="$S"',
    "gh query": 'id=$(gh api x --jq ".assets[] | select(.name == \\"$A\\") | .id")\ngh api "repos/r/assets/$id" > f',
    "builtins": 'C=$(cat f)\n[ "$C" = "$(cat g)" ] || echo "differs: $C" >&2\n[[ "$C" == a* ]]; test -n "$C"',
    "function that only prints": 'fail() { echo "error: $*" >&2; exit 1; }\nfail "bad: $(cat f)"',
    "two functions, one name": 'a() { local out; out=$(cat f); echo "$out" > g; }\nb() { local out; out=$1; mkdir -p "$out"; }\na; b d',
    "comment": '# gh api x -f content="$(base64 < f)"\ngh api x --input f  # not -f content="$(cat f)"',
    "single quotes": "echo 'gh api x -f content=\"$(cat f)\"'\ngrep -F '$(cat f)' g",
    "heredoc text": "cat > script.sh <<'EOF'\ngh api x -f content=\"$(cat f)\"\nEOF",
    "to a file": 'base64 < f > g\ncat a b >> "$GITHUB_STEP_SUMMARY"\ngh api x --input g',
    "a loop over words in an array": 'A=($(cat f)); for a in "${A[@]}" "$ROOT"/$(cat g); do shellcheck "$a"; done',
    "a loop over words in \"$@\"": 'v() { for p in "$@"; do sudo apt-get install -y "$p"; done; }\nv $(cat f)',
    "a loop over words": 'for v in $(cat f) a "b c"; do gh api x -f v="$v"; done',
    "programs in a loop over lines": 'while read -r l; do v=$(scripts/version.sh "$l"); gh api x -f v="$v" -f l="$l"; done < f',
    "a program with options in a function": 'v() { gh api x -f v="$(date -u +%s)" -f w="$(scripts/version.sh)"; cat; }\nv < f > g',
    "one line, read and printed": 'read -r v < f\nX=$(for a in 1 2; do echo "$v-$a"; done)\nX="$X$v"\ngh api x -f x="$X"',
    "a line changed in its loop": 'while read -r p; do p="${p#./}"; p="${p%%#*}"; p="$ROOT/$p"; p+=.sh; shellcheck "$p"; done < f',
    "a line that gets longer": 'while read -r p n; do p+="/$n"; shellcheck "$p"; done < f',
    "a local name made anew in the loop": 'v() { while read -r n u; do local o="$(basename "$u")"; o="$n-$o"; curl -fsSLo "$o" "$u"; done < f; }\nv',
    "a loop variable with the name of a line": 'v() { for l in a b; do L="$L --features $l"; done; cargo build $L; }\nwhile read -r l; do shellcheck "$l"; done < f\nv',
    "a name made anew in the loop": 'while read -r n url; do o="$(basename "$url")"; o="$n-$o"; curl -fsSLo "$o" "$url"; done < f',
    "a line of a loop in a loop": 'while read -r d; do ls "$d" | while read -r p; do p="$d/$p"; shellcheck "$p"; done; done < f',
    "what a program in a loop prints": 'X=$(while read -r l; do scripts/x.sh "$l"; done < f)\ngh api x -f x="$X"',
    "a program in a loop, to $GITHUB_ENV": 'while read -r l; do scripts/var.sh "$l" | tee -a "$GITHUB_ENV"; done < f',
    "programs in a function that gets the file": 'v() { scripts/list.sh | xargs -n 1 echo; cat; }\nv < f > g',
    "one line, copied in its loop": 'while read -r l; do X="$l"; gh api x -f x="$X"; done < f',
    "the last line, after the loop": 'while read -r l; do :; done < f\nB="$B$l"; X=$(for a in 1 2; do echo "$l"; done)\ngh api x -f b="$B" -f x="$X"',
    "a local variable with the name of a line": 'add() { local l="$1"; N+="$l"; }\nadd a; while read -r l; do echo "$l"; done < f\ngh api x -f n="$N"',
    "one line of each file": 'for p in a b; do read -r v < "$p"; N="$N $v"; done\ngh api x -f n="$N"',
    "a line printed inside its loop": 'while read -r l; do X=$(echo "$l" | tr a b); gh api x -f x="$X"; done < f',
    "a loop that prints elsewhere": 'N=$(while read -r l; do echo "note: $l" >&2; done < f; echo 1)\ngh api x -f n="$N"',
    "wrapped, small": 'gh api x -f sha="$(sudo -u root sha256sum f | cut -c1-64)" -f t="$(timeout 5 date)" -f u="$(env LC_ALL=C wc -c f)"',
    "tee to a file": 'cat f | tee g > /dev/null\necho "A=1" | tee -a "$GITHUB_ENV"',
    "set, small": 'set -euo pipefail\nset -- -X PUT x\ngh api "$@" --input f',
    "set --, by number": 'set -- "$(cat f)" PUT\ngh api -X "$2" x',
    "quotes in a heredoc for bash": 'ssh host bash -euo pipefail <<EOF\necho "a \\" $X"\ngh api x -f a="\\$(date)"\nEOF',
    "a script by name": "bash -e run.sh <<'EOF'\ngh api x -f content=\"$(cat f)\"\nEOF\npython3 run.py - <<'EOF'\nnot a python script\nEOF",
    "names of files": "while IFS= read -r -d '' p; do cp \"$p\" d/; done < <(find . -type f -print0)",
    "process substitution": 'diff <(cat f) <(cat g)\ngh api x --input <(cat f)',
    "test with operators": '[[ "$a" =~ ^(x|y)$ && ( "$b" < "$c" ) ]] || exit 1; gh api x -f a="$a"',
    "arithmetic": 'i=0; while (( i < 3 )); do i=$((i + 1)); done; for ((n = 0; n < 3; n++)); do gh api "x/$n"; done',
    "python reads a file": textwrap.dedent("""\
        python3 - <<'PY'
        import hashlib, subprocess
        data = open("f", "rb").read()
        subprocess.run(["gh", "api", "x", "--input", "-"], input=data, check=True)
        subprocess.run(["gh", "api", "x", "-f", "sha=" + hashlib.sha256(data).hexdigest(), "-f", f"n={len(data)}"], check=True)
        PY
        """),
    "python gets a field or a line": textwrap.dedent("""\
        python3 - <<'PY'
        import json, subprocess, tomllib
        from subprocess import check_output
        def get(url):
            return check_output(["curl", "-fsSL", url])
        subprocess.run(["x", json.loads(get("u"))["v"], tomllib.loads(check_output(["git", "show", "HEAD:Cargo.toml"], text=True))["package"]["name"]])
        pr = json.loads(check_output(["gh", "api", "repos/o/r/pulls/1"]))
        out = subprocess.run(["curl", "-fsSL", "https://example.invalid"], capture_output=True).stdout
        subprocess.run(["gh", "api", f"repos/o/r/commits/{pr['head']['sha']}", json.loads(out)["version"]], check=True)
        log = check_output(["git", "log", "--format=%H", "v1..v2"], text=True)
        for sha in log.split():
            subprocess.run(["git", "verify-commit", sha, log.splitlines()[-1]], check=True)
        PY
        """),
    "python prints a field": """T=$(python3 -c '
import json, subprocess
print(json.loads(subprocess.check_output(["gh", "api", "x"]))["tag_name"])')
gh release view "$T"
""",
    "python gets one value": textwrap.dedent("""\
        python3 - <<'PY'
        import subprocess
        sha = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        r = subprocess.run(["git", "show", "HEAD:f"], capture_output=True)
        subprocess.run(["gh", "api", "x", "-f", "sha=" + sha, "-f", f"rc={r.returncode}"], input=r.stdout)
        PY
        """),
}


def workflow(steps: str) -> str:
    """A workflow file with one job, `j`, on ubuntu."""
    return "on: push\njobs:\n  j:\n    runs-on: ubuntu-24.04\n    steps:\n" + textwrap.indent(textwrap.dedent(steps), "      ")


class ScannerTests(unittest.TestCase):
    def test_file_content_in_arguments_is_caught(self) -> None:
        for name, script in CAUGHT.items():
            with self.subTest(name):
                self.assertEqual(len(argv_check.scan_script(script)), 1, argv_check.scan_script(script))

    def test_accepted_forms_pass(self) -> None:
        for name, script in ACCEPTED.items():
            with self.subTest(name):
                self.assertEqual(argv_check.scan_script(script), [])

    def test_the_samples_are_shell(self) -> None:
        """A sample bash itself refuses would prove nothing about the scanner."""
        for name, script in {**CAUGHT, **ACCEPTED}.items():
            with self.subTest(name):
                proc = subprocess.run(["bash", "-n"], input=script, capture_output=True, text=True)
                self.assertEqual((proc.returncode, proc.stderr), (0, ""))

    def test_line_numbers(self) -> None:
        self.assertEqual([line for line, _ in argv_check.scan_script(OLD_APPCAST)], [5])
        script = "cat > g <<'EOF'\na\nb\nEOF\n\ngh api x \\\n  -f content=\"$(cat f)\"\n"
        self.assertEqual([line for line, _ in argv_check.scan_script(script)], [7])
        self.assertEqual([line for line, _ in argv_check.scan_script(CAUGHT["python heredoc"])], [7])

    def test_powershell(self) -> None:
        for script in (
            'gh api x -f "content=$(Get-Content -Raw f)"',
            '$c = [Convert]::ToBase64String([IO.File]::ReadAllBytes("f"))\n# note\ngh api x `\n  -f "content=$c"',
            '$c = Get-Content -Raw f\n& gh.exe api x -f "content=${c}"',
            'if ($true) {\n  gh api x -f "content=$(Get-Content -Raw f)"\n}',
            '$c = Get-Content -Raw f; gh api x -f "content=$c"',
            'Write-Host " # note"; gh api x -f "content=$(Get-Content -Raw f)"',
            '$c = Get-Content -Raw f\ngh api x -f "content=$c" -F "size=$($c.Length)"',
            '$c = Get-Content -Raw f\n$d = "$($c.Length) $c"\ngh api x -f "content=$d"',
            '$c = Get-Content -Raw f\ngh api x -f "content=$(Get-Content -Raw f)" -F "size=$($c.Length)"',
            '$d = "$((Get-Content f).Count) $(Get-Content -Raw f)"\ngh api x -f "content=$d"',
            'gh api x -F "size=$((Get-Item f).Length)" -f "content=$([IO.File]::ReadAllText("f"))"',
            'gh api x -F "size=$((Get-Item f).Length)" -f "content=$([Convert]::ToBase64String($b))"',
        ):
            with self.subTest(script):
                self.assertEqual(len(argv_check.scan_script(script, "pwsh")), 1)
        for script in (
            "gh api x --input f",
            "$c = Get-Content -Raw f\n$c | gh api x --input -",
            "$h = (Get-FileHash -Algorithm SHA256 f).Hash\ngh api x -f sha=$h",
            '# gh api x -f "content=$(Get-Content -Raw f)"',
            'gh api x --input f # not -f "content=$(Get-Content -Raw f)"',
            '$c = Get-Content -Raw f\n$n = (Get-Content f).Count; $ok = $c -match "x"; gh api x -F "size=$($c.Length)" -F n=$n -F ok=$ok',
            '$n = [IO.File]::ReadAllBytes("f").Length\n$c = Get-Content -Raw f\n$j = $c | ConvertFrom-Json\ngh x "$n $($j.items.Count) $($c.Trim().Length)"',
            "$v = Get-Content f | Where-Object { $_ -match '^v' } | Select-Object -First 1\n$c = Get-Content f\n$w = $c | Where-Object { $_ -match 'w' }\ngh x $v $w",
            '$ok = (Get-Content f) -match "x"; $n = (Get-Content f | Measure-Object -Line).Lines.Count\ngh x $ok $n',
            '$n = [Convert]::ToBase64String([IO.File]::ReadAllBytes("f")).Length + (Get-Content f)[0].Length\ngh x $n',
            '$c = Get-Content -Raw f\n$n = ($c -split "x").Count + $c[0].Length\n$h = Get-FileHash -InputStream ([IO.MemoryStream]::new($b.GetBytes($c)))\ngh x $n $h.Hash',
        ):
            with self.subTest(script):
                self.assertEqual(argv_check.scan_script(script, "pwsh"), [])

    def test_the_bad_line_of_every_shell(self) -> None:
        for shell in ("bash", "bash -e {0}", "sh", "pwsh", "pwsh -NoProfile -File {0}", "powershell", "python"):
            with self.subTest(shell):
                bad = BAD_LINE.get(shell.split()[0], BAD_LINE["bash"])
                self.assertEqual(len(argv_check.scan_script(f"\n{bad}\n", shell)), 1)

    def test_what_cannot_be_parsed_is_reported(self) -> None:
        for script, shell in (
            ('gh api x -f a="$(cat f)', "bash"),
            ("if true; then gh api x", "bash"),
            ("cat <<EOF\nno end", "bash"),
            ("python3 - <<'PY'\nif:\nPY", "bash"),
            ("echo x", "cmd"),
        ):
            with self.subTest(script), self.assertRaises(argv_check.ScanError):
                argv_check.scan_script(script, shell)


class WorkflowTests(unittest.TestCase):
    def check(self, text: str, allowed: dict) -> list:
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp, "w.yml")
            path.write_text(text, encoding="utf-8")
            return argv_check.check_workflows([path], allowed)

    def test_no_workflow_has_file_content_on_a_command_line(self) -> None:
        self.assertIn(RELEASE_YML, WORKFLOWS)
        self.assertEqual(argv_check.check_workflows(WORKFLOWS), [])

    def test_every_real_block_is_read_to_its_end(self) -> None:
        """A quote or heredoc read wrongly would hide the rest of a block: a bad line added at the end must be found."""
        for path in WORKFLOWS:
            for job, step, shell, script in argv_check.run_blocks(path):
                bad = BAD_LINE.get(shell.split()[0], BAD_LINE["bash"])
                with self.subTest(f"{path.name} {job} {step}"):
                    found = argv_check.scan_script(f"{script}\n{bad}\n", shell)
                    self.assertEqual(len(found), len(argv_check.scan_script(script, shell)) + 1)
                    if bad == BAD_LINE["pwsh"]:  # read line by line: the same inside a block
                        self.assertEqual(argv_check.scan_script(f"{script}\nif ($true) {{\n  {bad}\n}}\n", shell)[-1][1], found[-1][1])

    def test_the_v132_steps_are_reported_by_name(self) -> None:
        text = workflow("- name: Publish the appcast to main\n  run: |\n" + textwrap.indent(OLD_APPCAST, "    "))
        (problem,) = self.check(text, {})
        self.assertIn("w.yml: job j, step 'Publish the appcast to main', line 5", problem)

    def test_exceptions(self) -> None:
        bad = workflow('- name: put\n  run: gh api x -f content="$(cat f)"\n')
        good = workflow("- name: put\n  run: gh api x --input f\n")
        key = ("w.yml", "j", "put")
        self.assertEqual(self.check(bad, {key: "f is one line"}), [])
        self.assertEqual(len(self.check(bad, {("w.yml", "j", "other"): "no such step"})), 2, "the finding and the stale entry")
        self.assertIn("take the entry out", self.check(good, {key: "f is one line"})[0])
        self.assertEqual(self.check(good, {("another.yml", "j", "put"): "not in this run"}), [])

    def test_the_shell_of_a_step(self) -> None:
        text = """\
            on: push
            defaults: {run: {shell: sh}}
            jobs:
              a:
                runs-on: windows-2025
                defaults: {run: {shell: pwsh}}
                steps: [{run: a}, {run: b, shell: bash}]
              b:
                runs-on: windows-2025
                steps: [{run: c}]
            """
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp, "w.yml")
            path.write_text(textwrap.dedent(text), encoding="utf-8")
            self.assertEqual([b[2] for b in argv_check.run_blocks(path)], ["pwsh", "bash", "sh"])
            path.write_text("on: push\njobs: {a: {runs-on: windows-2025, steps: [{run: a}]}}", encoding="utf-8")
            self.assertEqual([b[2] for b in argv_check.run_blocks(path)], ["pwsh"], "the runner's default")

    def test_ci_and_makefile_registration(self) -> None:
        name = "tools/test_check_workflow_argv.py"
        ci = argv_check.load_yaml(argv_check.WORKFLOWS / "ci.yml")
        self.assertTrue(any(name in str(s.get("run", "")) for s in ci["jobs"]["python"]["steps"]), "ci.yml's python job must run it")
        self.assertIn(name, (REPO_ROOT / "Makefile").read_text(encoding="utf-8"))


# Stands in front of every program a step names. macOS has no limit for one argument (only 1 MiB for all of them), so the
# size is checked here, the same on every system. {real} maps a program to what it then runs.
GUARD = """\
#!{python} -IS
import os, sys
name = os.path.basename(sys.argv[0])
for text in [*sys.argv[1:], *(k + "=" + v for k, v in os.environ.items())]:
    if len(os.fsencode(text)) >= 128 * 1024:
        sys.exit(name + ": Argument list too long")
real = {real!r}[name]
os.execv(real, [real, *sys.argv[1:]])
"""

# gh, for the calls the publish steps make. State is in $FAKE_GH: `main` (the blob SHA on main, or no file), `release/` (the
# published assets and notes, or no folder), and what the step sent: `put.json`, `create.json`.
FAKE_GH = """\
#!{python} -IS
import base64, hashlib, json, os, pathlib, sys
args, state = sys.argv[1:], pathlib.Path(os.environ["FAKE_GH"])
release, main = state / "release", state / "main"
value = lambda *names: next(args[i + 1] for i, a in enumerate(args) if a in names)
if args[:1] == ["api"] and "PUT" in args:
    if "--input" in args:
        body = json.loads(sys.stdin.read() if value("--input") == "-" else pathlib.Path(value("--input")).read_text())
    else:
        body = dict(args[i + 1].split("=", 1) for i, a in enumerate(args) if a == "-f")
    (state / "put.json").write_text(json.dumps(dict(body, path=args[3])))
elif args[:1] == ["api"] and "/contents/" in args[1]:
    if not main.exists():
        sys.exit("gh: Not Found (HTTP 404)")
    print(main.read_text())
elif args[:1] == ["api"] and "/git/blobs/" in args[1]:
    print(base64.b64encode(b"format=shanjie-windows-update-v1\\nversion=1.3.2\\n").decode())
elif args[:1] == ["api"] and "/releases/tags/" in args[1]:
    digest = lambda p: "sha256:" + hashlib.sha256(p.read_bytes()).hexdigest()
    print(json.dumps({{"assets": [{{"name": p.name, "digest": digest(p)}} for p in release.iterdir()]}}))
elif args[:2] == ["release", "view"]:
    if not release.exists():
        sys.exit("release not found")
    if "body" in args:
        print((state / "notes.md").read_text(), end="")
    elif "assets" in args:
        print("\\n".join(p.name for p in release.iterdir()))
elif args[:2] == ["release", "download"]:
    pathlib.Path(value("-O")).write_bytes((release / value("-p")).read_bytes())
elif args[:2] == ["release", "list"]:
    print("v1.3.2\\nvchewing-dict-2\\nv1.3.1")
elif args[:2] == ["release", "create"]:
    notes = pathlib.Path(value("--notes-file")).read_text()
    (state / "create.json").write_text(json.dumps({{"args": args, "notes": notes}}))
else:
    sys.exit("unexpected gh call: " + repr(args)[:500])
"""

# The one use the steps make of GNU find's -printf, for a find without it (macOS).
FIND_P = """\
#!{python} -IS
import pathlib, sys
assert sys.argv[2:] == ["-mindepth", "1", "-printf", "%P\\\\n"], sys.argv
print("\\n".join(str(p.relative_to(sys.argv[1])) for p in pathlib.Path(sys.argv[1]).rglob("*")))
"""

# Over the limit as it is, and in base64 (264 KB); under macOS's 1 MiB for all arguments, so that a step which does put it
# in one meets the guard above and not the system's own limit.
LARGE = ("善解" * 33_000 + "\n").encode()
VERSION, DATA_VERSION = "1.4.0", "2026.12.27"


class PublishStepTests(unittest.TestCase):
    """The steps of release.yml's `publish` job that send a file which can grow."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.steps = {step: script for job, step, _, script in argv_check.run_blocks(RELEASE_YML) if job == "publish"}

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = pathlib.Path(tmp.name).resolve()
        self.state, self.runner = self.tmp / "gh", self.tmp / "runner"
        self.signed = self.runner / "signed"
        self.state.mkdir()
        self.signed.mkdir(parents=True)
        self.env = {"RUNNER_TEMP": self.runner, "FAKE_GH": self.state, "GITHUB_REPOSITORY": "owner/repo", "GITHUB_REF_NAME": f"v{VERSION}"}

    def run_step(self, script: str, **env: object) -> subprocess.CompletedProcess:
        """Run `script` the way the runner does, with every external program it names behind GUARD and gh replaced."""

        def program(path: pathlib.Path, text: str, **values: object) -> str:
            path.parent.mkdir(exist_ok=True)
            path.write_text(text.format(python=sys.executable, **values), encoding="utf-8")
            path.chmod(0o755)
            return str(path)

        real = {p: found for p in argv_check.ShellScan(script).programs if (found := shutil.which(p))}
        real["gh"] = program(self.tmp / "fakes" / "gh", FAKE_GH)
        if "find" in real and subprocess.run([real["find"], self.state, "-printf", ""], capture_output=True).returncode != 0:
            real["find"] = program(self.tmp / "fakes" / "find", FIND_P)
        guards = self.tmp / "guards"
        shutil.rmtree(guards, ignore_errors=True)
        for name in real:
            program(guards / name, GUARD, real=real)
        environ = {**os.environ, "PATH": f"{guards}:{os.environ['PATH']}", **{k: str(v) for k, v in {**self.env, **env}.items()}}
        path = self.tmp / "step.sh"
        path.write_text(script, encoding="utf-8")
        return subprocess.run(["bash", "-e", path], cwd=self.signed, env=environ, capture_output=True, text=True, timeout=300)

    def sent(self, name: str) -> dict:
        return json.loads((self.state / name).read_text(encoding="utf-8"))

    def publish_file(self, step: str, path: pathlib.Path, served: str, content: bytes) -> None:
        """Run a step that writes `path` to main: once over a file on main, once with none there."""
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(content)
        for sha in ("1" * 40, None):
            (self.state / "put.json").unlink(missing_ok=True)
            (self.state / "main").unlink(missing_ok=True)
            if sha:
                (self.state / "main").write_text(sha)
            proc = self.run_step(self.steps[step], TAGGED=sha or "absent", WIN_X64_SETUP="setup.exe")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            put = self.sent("put.json")
            self.assertEqual((put["path"], put["branch"], put.get("sha")), (f"repos/owner/repo/contents/{served}", "main", sha))
            self.assertEqual(base64.b64decode(put["content"]), content)

    def test_the_guard_stops_the_v132_lines(self) -> None:
        path = self.tmp / "appcast.xml"
        for content in (b"<rss/>\n", LARGE):
            path.write_bytes(content)
            proc = self.run_step("set -euo pipefail\n" + OLD_APPCAST, F=path, MAIN="1" * 40)
            if content == LARGE:
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("Argument list too long", proc.stderr)
                self.assertFalse((self.state / "put.json").exists())
            else:
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(base64.b64decode(self.sent("put.json")["content"]), content)
                (self.state / "put.json").unlink()

    def test_the_appcast(self) -> None:
        self.publish_file("Publish the appcast to main", self.signed / "appcast.xml", "appcast.xml", LARGE)

    def test_the_windows_update_manifest(self) -> None:
        setup = "a" * 64
        (self.state / "release").mkdir()
        (self.state / "release" / "setup.exe.sha256").write_text(f"{setup}  setup.exe\n")
        manifest = f"format=shanjie-windows-update-v1\nversion={VERSION}\nsha256_x64={setup}\n".encode() + LARGE
        path = self.runner / "windows-feed" / "windows-update.txt"
        self.publish_file("Publish windows-update.txt to main", path, "windows-update.txt", manifest)

    def test_the_release_notes(self) -> None:
        """Both ways through "Create the GitHub release": a new release, and a rerun that compares the published notes."""
        if not shutil.which("sha256sum") or not shutil.which("jq"):
            self.skipTest("the step needs sha256sum and jq")
        checkout = self.tmp / "checkout"
        notes = checkout / "docs" / "releases" / f"v{VERSION}.md"
        notes.parent.mkdir(parents=True)
        notes.write_bytes(LARGE)
        linux = checkout / "packaging" / "linux"
        linux.mkdir(parents=True)
        (linux / "data-version").write_text(DATA_VERSION + "\n")
        shutil.copy(REPO_ROOT / "packaging" / "linux" / "distros.json", linux)
        distros = [d["distro"] for d in json.loads((linux / "distros.json").read_text())]

        def digest(data: bytes) -> str:
            return hashlib.sha256(data).hexdigest()

        def assets(folder: pathlib.Path, names: list) -> dict:
            folder.mkdir(exist_ok=True)
            for name in names:
                (folder / name).write_text(name)
            return {name: f"{digest(name.encode())}  {name}\n" for name in names}

        base = f"bopomola-{VERSION}"
        env = {"ZIP": f"{base}-macos.zip", "IZIP": f"{base}-macos-installer.zip"}
        windows = {f"WIN_{arch.upper()}_{kind}": f"{base}-{arch}{end}" for arch in ("x64", "arm64") for kind, end in (("MSI", ".msi"), ("SETUP", "-setup.exe"))}
        for folder, names in ((self.signed, env.values()), (self.runner / "windows-release", windows.values())):
            sums = assets(folder, list(names))
            for name, line in sums.items():
                (folder / f"{name}.sha256").write_text(line)
        order = ("WIN_ARM64_SETUP", "WIN_ARM64_MSI", "WIN_X64_SETUP", "WIN_X64_MSI")
        folder, checksums = self.runner / "linux-release-assets", f"bopomola-linux-{VERSION}-SHA256SUMS"
        data = [f"bopomola-data_{DATA_VERSION}_all.deb", f"bopomola-data-{DATA_VERSION}-1.noarch.rpm", f"bopomola-data-{DATA_VERSION}-1-any.pkg.tar.zst"]
        sums = assets(folder, data + [f"{base}-linux-{d}-{arch}.tar.gz" for d in distros for arch in ("x86_64", "aarch64")])
        (folder / checksums).write_text("".join(sums.values()))
        (folder / f"{checksums}.asc").write_text("signature")
        for name in (checksums, f"{checksums}.asc"):
            sums[name] = f"{digest((folder / name).read_bytes())}  {name}\n"
        (folder / "release-assets-sums.sha256").write_text("".join(sums.values()))
        env |= windows | {
            "GITHUB_WORKSPACE": checkout,
            "VERSION": VERSION,
            "WIN_VERSION": VERSION,
            "LINUX_VERSION": VERSION,
            "LINUX_DATA_VERSION": DATA_VERSION,
            "WIN_SUMS_SHA256": digest(b"".join((self.signed.parent / "windows-release" / f"{windows[k]}.sha256").read_bytes() for k in order)),
            "LINUX_RELEASE_ASSETS_SUMS_SHA256": digest((folder / "release-assets-sums.sha256").read_bytes()),
        }
        before = sorted(self.signed.iterdir())
        script = self.steps["Create the GitHub release"]
        proc = self.run_step(script, **env)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.sent("create.json")["notes"].encode(), LARGE)
        self.assertIn("--latest=true", self.sent("create.json")["args"])

        # The rerun: the release has what the first run would have uploaded, and starts from the same signed folder.
        published = self.state / "release"
        published.mkdir()
        for path in list(self.signed.iterdir()):
            shutil.copy(path, published)
            if path not in before:
                path.unlink()
        (self.state / "create.json").unlink()
        for body, warned in ((LARGE, False), (LARGE + b"edited\n", True)):
            (self.state / "notes.md").write_bytes(body)
            for path in list(self.signed.iterdir()):
                if path not in before:
                    path.unlink()
            proc = self.run_step(script, **env)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertFalse((self.state / "create.json").exists())
            self.assertEqual(bool(re.search(r"::warning::.* notes differ", proc.stdout)), warned)


if __name__ == "__main__":
    unittest.main()
