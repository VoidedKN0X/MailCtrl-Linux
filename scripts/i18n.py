#!/usr/bin/env python3
"""Translations for the Ctrl series Linux ports.

  i18n.py wrap <crate>                       mark user-facing strings (t() / f())
  i18n.py table <crate> <android-res-dir>    build data/i18n/{nl,fr,de}.json from the
                                             Android app's strings (+ data/i18n/manual-*.json),
                                             and list what's missing in data/i18n/missing.tsv
"""
import json, os, re, subprocess, sys

SKIP_FILES = {"i18n.rs", "theme.rs", "rt.rs"}
SKIP_LINE = re.compile(r'tracing::|include_str!|concat!|env!\(|add_css_class|css_classes|icon_name|from_icon_name|action_name|'
                       r'json!\(|get_field|\.header\(|property\(|ElementFactory|child_by_name|add_named|visible_child_name|'
                       r'set_visible_child_name|Some\("app\.|Some\("[a-z]+\.[a-z\-]+(::|")|connect_[a-z_]+\(Some\(|bail!|anyhow!|'
                       r'context\(|with_context|ensure!|\bpanic!|expect\(|println!|eprintln!|#\[|lookup_icon|load_from_resource|'
                       r'resources_lookup|register_|SimpleAction::new|\.query\(|Command::new|\.args\(|\.arg\(|std::env::args|'
                       r'set_response_appearance|set_default_response|connect_response|\.position\(|starts_with|ends_with|'
                       r'contains\(|split|replace\(|strip_prefix|trim_|application_id|DBus|call_future|call_sync|'
                       r'signal_subscribe|\.text\("|Some\("cancel"\)|"ok" =>|r == "|r != "|response')

def human(s):
    if len(s) < 2 or "::" in s or "://" in s or s.startswith(("/", "#", ".")) or s.endswith("-symbolic"):
        return False
    if "{{" in s or "\\u" in s:
        return False
    if re.fullmatch(r"[a-z0-9_.\-|:%]+", s):      # ids, keys, css, actions
        return False
    if re.fullmatch(r"[A-Za-z0-9_]+", s) and not re.fullmatch(r"[A-Z][a-z]+", s):
        return False
    return bool(re.search(r"[A-Za-z]{2}", s))

LIT = re.compile(r'(?<![A-Za-z0-9_#])"((?:[^"\\]|\\.)*)"')

def convert_format(line, start):
    """Turn format!("…", args) beginning at `start` into crate::i18n::f(…). Returns (new_line, ok)."""
    m = re.compile(r'format!\(\s*"((?:[^"\\]|\\.)*)"').match(line, start)
    if not m:
        return line, False
    tmpl = m.group(1)
    if not human(re.sub(r"\{[^}]*\}", "", tmpl)):
        return line, False
    # find the matching close paren of format!(
    depth, i = 0, line.index("(", start)
    j = i
    while j < len(line):
        c = line[j]
        if c == '"':
            j += 1
            while j < len(line) and line[j] != '"':
                j += 2 if line[j] == "\\" else 1
        elif c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
            if depth == 0:
                break
        j += 1
    if depth != 0:
        return line, False
    rest = line[m.end():j].strip()
    args = []
    if rest.startswith(","):
        # split top-level commas
        cur, d, k, rest = "", 0, 0, rest[1:]
        while k < len(rest):
            c = rest[k]
            if c == '"':
                q = k
                k += 1
                while k < len(rest) and rest[k] != '"':
                    k += 2 if rest[k] == "\\" else 1
                cur += rest[q:k + 1]
            else:
                if c in "([{":
                    d += 1
                if c in ")]}":
                    d -= 1
                if c == "," and d == 0:
                    args.append(cur.strip()); cur = ""
                else:
                    cur += c
            k += 1
        if cur.strip():
            args.append(cur.strip())
    pos = 0
    pairs, new_tmpl = [], ""
    for part in re.split(r"(\{[^}]*\})", tmpl):
        mm = re.fullmatch(r"\{([A-Za-z_][A-Za-z0-9_]*)?(:[^}]*)?\}", part)
        if not mm:
            new_tmpl += part
            continue
        name, spec = mm.group(1), mm.group(2) or ""
        if name is None:
            if pos >= len(args):
                return line, False
            expr = args[pos]
            if "=" in expr and not expr.startswith(("=", "!")) and re.match(r"^[A-Za-z_]\w*\s*=[^=]", expr):
                return line, False
            name = f"a{pos}"
            pos += 1
        else:
            named = [a for a in args if re.match(rf"^{name}\s*=[^=]", a)]
            expr = named[0].split("=", 1)[1].strip() if named else name
        value = f'format!("{{{spec}}}", {expr})' if spec else f"&{expr}" if not expr.startswith("&") else expr
        if spec:
            value = "&" + value
        pairs.append(f'("{name}", {value} as &dyn std::fmt::Display)')
        new_tmpl += "{" + name + "}"
    call = f'crate::i18n::f("{new_tmpl}", &[{", ".join(pairs)}])'
    return line[:start] + call + line[j + 1:], True

def wrap_file(path):
    src = open(path).read().split("\n")
    out = []
    for line in src:
        stripped = line.strip()
        if stripped.startswith("//") or SKIP_LINE.search(line) and "toast(" not in line:
            out.append(line); continue
        # format! first (from the right, so offsets stay valid)
        for fm in reversed(list(re.finditer(r"format!\(", line))):
            line, _ = convert_format(line, fm.start())
        res, last = "", 0
        for m in LIT.finditer(line):
            s = m.group(1)
            before = line[max(0, m.start() - 20):m.start()]
            after = line[m.end():m.end() + 4]
            if before.rstrip().endswith(("crate::i18n::t(", "crate::i18n::f(")) or after.lstrip().startswith("=>"):
                continue
            if before.rstrip().endswith(("==", "!=", "case")) or not human(s) or "{" in s:
                continue
            res += line[last:m.start()] + f'crate::i18n::t("{s}")'
            last = m.end()
        out.append(res + line[last:])
    return src, out

def cargo_errors(crate):
    r = subprocess.run(["cargo", "build", "--message-format=short"], cwd=crate, capture_output=True, text=True,
                       env={**os.environ, "PATH": os.path.expanduser("~/.cargo/bin") + ":" + os.environ["PATH"]})
    errs = set()
    for l in r.stderr.splitlines():
        m = re.match(r"(src/[^:]+):(\d+):\d+: error", l)
        if m:
            errs.add((m.group(1), int(m.group(2))))
    return errs, r.returncode

def wrap(crate):
    originals = {}
    for root, _, files in os.walk(os.path.join(crate, "src")):
        for f in files:
            if f.endswith(".rs") and f not in SKIP_FILES and "/api" not in root:
                p = os.path.join(root, f)
                orig, new = wrap_file(p)
                if orig != new:
                    originals[os.path.relpath(p, crate)] = orig
                    open(p, "w").write("\n".join(new))
    for _ in range(12):
        errs, rc = cargo_errors(crate)
        if rc == 0:
            break
        fixed = 0
        for f, line in errs:
            if f in originals:
                cur = open(os.path.join(crate, f)).read().split("\n")
                if cur[line - 1] != originals[f][line - 1]:
                    cur[line - 1] = originals[f][line - 1]
                    open(os.path.join(crate, f), "w").write("\n".join(cur))
                    fixed += 1
        if fixed == 0:
            print("errors not caused by wrapping:", sorted(errs)[:10])
            break
    print("wrap done, files changed:", len(originals))

def android(res):
    out = {}
    for lang, d in [("en", "values"), ("nl", "values-nl"), ("fr", "values-fr"), ("de", "values-de")]:
        s = open(os.path.join(res, d, "strings.xml")).read()
        m = {}
        def clean(v):
            return v.replace("\\'", "'").replace('\\"', '"').replace("\\n", "\n").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">")
        for k, v in re.findall(r'<string name="([^"]+)"[^>]*>(.*?)</string>', s, re.S):
            m[k] = clean(v)
        # Plurals: every quantity is its own entry (name#one, name#other, …); "one" and "other"
        # are what the code uses (French "many" falls back to "other").
        for k, body in re.findall(r'<plurals name="([^"]+)"[^>]*>(.*?)</plurals>', s, re.S):
            for q, v in re.findall(r'<item quantity="([a-z]+)">(.*?)</item>', body, re.S):
                m[f"{k}#{q}"] = clean(v)
        out[lang] = m
    return out

def norm(s):
    s = re.sub(r"%(\d+\$)?[sd]|\{[^}]*\}", "{}", s)
    return s.replace("…", "...").replace("’", "'").strip()

def table(crate, res):
    used = set()
    for root, _, files in os.walk(os.path.join(crate, "src")):
        for f in files:
            if f.endswith(".rs"):
                s = open(os.path.join(root, f)).read()
                used |= set(re.findall(r'(?<![A-Za-z0-9_])[tf]\("((?:[^"\\]|\\.)*)"', s))
                for one, other in re.findall(r'(?<![A-Za-z0-9_])plural\([^,]+,\s*"((?:[^"\\]|\\.)*)",\s*"((?:[^"\\]|\\.)*)"', s):
                    used |= {one, other}
    a = android(res)
    by_en = {}
    for k, v in a["en"].items():
        by_en.setdefault(norm(v), k)
    os.makedirs(os.path.join(crate, "data", "i18n"), exist_ok=True)
    missing = []
    tables = {l: {} for l in ["nl", "fr", "de"]}
    def unesc(x):
        return x.replace("\\n", "\n").replace('\\"', '"').replace("\\'", "'").replace("\\\\", "\\")
    for s in sorted(used):
        k = unesc(s)
        key = by_en.get(norm(k))
        names = re.findall(r"\{([A-Za-z_][A-Za-z0-9_]*)\}", s)
        for l in tables:
            manual = os.path.join(crate, "data", "i18n", f"manual-{l}.json")
            man = json.load(open(manual)) if os.path.exists(manual) else {}
            if k in man:
                tables[l][k] = man[k]
                continue
            if key and key in a[l]:
                tr = a[l][key]
                seq = iter(names)
                # Android's %N$ in the order they appear in its English text, matched to our
                # {names} in the order they appear in ours.
                order = [int(x[:-1]) for x in re.findall(r"%(\d+\$)[sd]", a["en"][key])]
                by_index = {n: names[i] for i, n in enumerate(order) if i < len(names)}
                def ph(m):
                    idx = m.group(1)
                    if idx:
                        n = int(idx[:-1])
                        return "{" + by_index[n] + "}" if n in by_index else m.group(0)
                    return "{" + next(seq, "x") + "}"
                tables[l][k] = re.sub(r"%(\d+\$)?[sd]", ph, tr).replace("%%", "%")
            else:
                missing.append((l, k.replace("\n", "\\n")))
    for l, t in tables.items():
        json.dump(t, open(os.path.join(crate, "data", "i18n", f"{l}.json"), "w"), ensure_ascii=False, indent=0, sort_keys=True)
    with open(os.path.join(crate, "data", "i18n", "missing.tsv"), "w") as fh:
        for l, s in missing:
            fh.write(f"{l}\t{s}\n")
    total = len(used)
    print(f"strings: {total}; from Android: nl {len(tables['nl'])}, fr {len(tables['fr'])}, de {len(tables['de'])}; missing per language: {len(missing)//3}")

if __name__ == "__main__":
    if sys.argv[1] == "wrap":
        wrap(sys.argv[2])
    else:
        table(sys.argv[2], sys.argv[3])
