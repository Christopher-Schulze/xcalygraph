"""References of COBOL sources, their copybooks, JCL, BMS maps and CICS definitions, read by the rules of the language.

Usage: cobol-uses.py ROOT PREFIX [--copy DIR]... [--skip GLOB]... [--dump-text DIR]
  Reads *.cbl *.cob *.cobol (programs), any member that a COPY or INCLUDE names, *.jcl *.prc *.proc,
  *.bms, *.csd, *.ddl *.dcl *.sql below ROOT. Nothing is compiled or run. --copy orders the folders
  (relative to ROOT, globs allowed) of a member that several folders hold; --skip leaves files out;
  --dump-text writes each program expanded, without columns, comments and EXEC blocks, for
  check-cobol-antlr.mjs. Every place is physical: text of a copybook lies in the copybook. Writes
  PREFIX.decls.tsv       kind file line last name written program parent
  PREFIX.uses.tsv        form source line owner_line owner state target target_line target_name detail
                         state: exact, ambiguous (several declarations), proven (all values of a
                         variable are literals), candidate (some are), external, dynamic, unknown
  PREFIX.unresolved.tsv  file line word verb program   (words that are neither names nor COBOL)
"""

import bisect
import collections
import fnmatch
import glob
import os
import re
import sys

PROGRAMS = (".cbl", ".cob", ".cobol", ".pco", ".sqb")
MEMBERS = ("", ".cpy", ".cbl", ".cob", ".cobol", ".copy", ".cpb", ".inc", ".dcl", ".dclgen")
JCL = (".jcl", ".prc", ".proc")
HEADERS = "IDENTIFICATION ID ENVIRONMENT DATA PROCEDURE".split()
COMMENT_PARAGRAPHS = "AUTHOR INSTALLATION DATE-WRITTEN DATE-COMPILED DATE-MODIFIED SECURITY REMARKS".split()
VERBS = set("""ACCEPT ADD ALLOCATE ALTER CALL CANCEL CLOSE COMMIT COMPUTE CONTINUE DELETE DISPLAY DIVIDE ENTRY EVALUATE
EXHIBIT EXIT FREE GENERATE GO GOBACK IF INITIALIZE INITIATE INSPECT INVOKE JSON MERGE MOVE MULTIPLY OPEN PERFORM
RAISE READ READY RELEASE RESET RETURN REWRITE ROLLBACK SEARCH SET SORT START STOP STRING SUBTRACT TERMINATE TRANSFORM
UNLOCK UNSTRING USE VALIDATE WHEN WRITE XML ELSE THEN NEXT END-IF END-PERFORM END-EVALUATE END-READ END-WRITE
END-CALL END-STRING END-UNSTRING END-COMPUTE END-ADD END-SUBTRACT END-MULTIPLY END-DIVIDE END-SEARCH END-START
END-REWRITE END-RETURN END-DELETE END-ACCEPT END-DISPLAY END-XML END-JSON""".split())
WORDS = set("""ABS ADDRESS ADVANCING AFTER ALL ALPHABET ALPHABETIC ALPHABETIC-LOWER ALPHABETIC-UPPER ALPHANUMERIC ALSO AND ANY
ARE ARGUMENT-NUMBER ARGUMENT-VALUE ASCENDING ASSIGN AT ATTRIBUTE BEFORE BELL BINARY BLANK BLOCK BY CHARACTER CHARACTERS CLASS CODE COLUMN COL COMMA
COMMAND-LINE CONTENT CONVERTING CORR CORRESPONDING COUNT CR CRT CURRENCY CURSOR CYCLE DATE DAY DAY-OF-WEEK DEBUGGING DECIMAL-POINT
DECLARATIVES DEFAULT DELIMITED DELIMITER DEPENDING DESCENDING DIVISION DOWN DUPLICATES DYNAMIC EBCDIC ENCODING END END-OF-PAGE ENVIRONMENT
ENVIRONMENT-NAME ENVIRONMENT-VALUE EOP EQUAL EQUALS ERASE ERROR ESCAPE EXCEPTION EXCEPTION-STATUS EXCLUSIVE EXTEND EXTERNAL FALSE FILE FILLER FIRST FOR FOREVER FROM
FUNCTION GIVING GLOBAL GREATER HIGH-VALUE HIGH-VALUES HIGHLIGHT I-O IN INDEX INDEXED INITIAL INPUT INTO INVALID IS JUSTIFIED KEY LAST
LEADING LEFT LENGTH LESS LINE LINES LINKAGE LOCK LOW-VALUE LOW-VALUES LOWLIGHT MODE NATIVE NEGATIVE NO NOT NULL NULLS NUMERIC NUMERIC-EDITED OF OFF OMITTED ON
OPTIONAL OR ORDER OTHER OUTPUT OVERFLOW PAGE PARAGRAPH PARSE PIC PICTURE POINTER POSITIVE PROCEDURE PROCEED PROCESSING PROGRAM
QUOTE QUOTES RANDOM RECORD RECORDS REFERENCE REMAINDER REPLACING RETURN-CODE RETURNING REVERSE-VIDEO REVERSED REWIND RIGHT ROUNDED RUN
SCREEN SECONDS SECTION SECURE SENTENCE SEPARATE SEQUENCE SEQUENTIAL SHARING SIGN SIGNED SIZE SORT-RETURN SPACE SPACES STANDARD STANDARD-1 STATUS SYMBOLIC SYSERR SYSERR SYSIN SYSOUT SYSIPT CONSOLE
TALLY TALLYING TEST THAN THROUGH THRU TIME TIMES TIMEOUT TO TRAILING TRUE UNDERLINE UNIT UNSIGNED UNTIL UP UPDATE UPON UNBOUNDED INITIALIZED CHAINING TOWARD-LESSER TOWARD-GREATER NEAREST-EVEN STDERR STDOUT STDIN B-AND B-OR B-XOR B-NOT B-SHIFT-L B-SHIFT-R ALTERNATE USING VALUE VALUES VARYING
WAIT WITH WORDS YYYYMMDD YYYYDDD ZERO ZEROES ZEROS WHEN-COMPILED XML-CODE XML-EVENT XML-TEXT SQLCODE SQLSTATE NESTED NATIONAL DATA PRINTER GENERATE STDCALL STATIC ENTRY MINUS NUMBER REEL
FOREGROUND-COLOR BACKGROUND-COLOR AUTO REQUIRED FULL BEEP BLINK PROMPT EIBCALEN EIBAID EIBRESP EIBRESP2 EIBTRNID EIBTRMID EIBDATE EIBTIME EIBTASKN EIBFN EIBRCODE EIBCPOSN EIBDS EIBREQID EIBRSRCE
DFHRESP DFHVALUE DIBSTAT DIBSEGM""".split())
READ, WRITE, UPDATE, PASS = "read", "write", "update", "pass"

Token = collections.namedtuple("Token", "kind text up file line written glued", defaults=("", False))
# kind: w word or number, s literal, . period, p other sign, = pseudo text (text is a list of tokens)
LEXER = re.compile(r"""(?P<space>[\s,;]+)|(?P<text>[xXnNzZbBgGhHuU]?(?:"(?:[^"\n]|"")*"?|'(?:[^'\n]|'')*'?))
|(?P<pseudo>==)|(?P<number>[+-]?\d*\.\d+(?:[eE][+-]?\d+)?|\d+(?![\w\-]))|(?P<word>[^\W_][\w\-#@$]*|[\$#@][\w\-#@$]+)|(?P<period>\.)|(?P<sign><=|>=|<>|\*\*|.)""", re.X | re.S)


def upper(text):
    return text.upper()


def is_free(lines):
    """Free format: stated, else by the column of the first division header or program name."""
    for line in lines[:60]:
        stated = re.search(r"(?:>>\s*SOURCE\s+(?:FORMAT\s+)?(?:IS\s+)?|\$SET\s+SOURCEFORMAT\s*\(?\s*[\"']?)(FREE|FIXED)", line, re.I)
        if stated:
            return upper(stated[1]) == "FREE"
    for line in lines:
        found = re.match(r"(\s*(?:\d+\s+)?)(?:IDENTIFICATION|ID)\s+DIVISION|(\s*)PROGRAM-ID\s*\.", line, re.I)
        if found and (len(line) < 7 or line[6] not in "*/"):
            return found.end(1) < 7 if found[1] is not None else found.end(2) < 7
    # A member without a header: fixed if no line has code left of column 8.
    code = [line for line in lines if line.strip() and not line.lstrip().startswith("*>")]
    return any(re.search(r"[^\d\s]", line[:6]) or (len(line) > 6 and line[6] not in " *-/dD$") for line in code) \
        and not all(len(line) > 6 and line[6] in " *-/dD$" for line in code)


def open_quote(text):
    """The quote that is still open at the end of a line, and the text without its `*>` comment."""
    quote, at = "", 0
    while at < len(text):
        sign = text[at]
        if quote:
            if sign == quote:
                if text[at + 1:at + 2] == quote:
                    at += 1
                else:
                    quote = ""
        elif sign in "\"'":
            quote = sign
        elif text.startswith("*>", at):
            return "", text[:at]
        at += 1
    return quote, text


class Source:
    """One physical file as tokens."""

    def __init__(self, path, name, free=None):
        with open(path, encoding="latin-1", newline=None) as handle:
            lines = handle.read().split("\n")
        lines = [line.rstrip("\r\x1a") for line in lines]
        self.name, self.count = name, len(lines)
        self.free = is_free(lines) if free is None else free
        self.area_a = set()
        self.tokens = list(self.lex(*self.logical(lines)))

    def logical(self, lines):
        parts, starts, numbers, size, quote = [], [], [], 0, ""
        free = self.free
        for number, line in enumerate(lines, 1):
            tabbed = "\t" in line
            line = line.expandtabs(8)
            stated = re.match(r"\s*(?:>>|\$SET\b)(.*)", line, re.I) or re.match(r"......\s?\s*(?:>>|\$SET\b)(.*)", line, re.I)
            if stated and not quote:
                mode = re.search(r"SOURCE\s*(?:FORMAT)?\s*(?:IS|\()?\s*[\"']?(FREE|FIXED)", stated[1], re.I)
                if mode:
                    free = upper(mode[1]) == "FREE"
                continue
            joined = False
            if free:
                code = line
            else:
                mark = line[6:7]
                if mark in ("*", "/", "D", "d", "$"):
                    continue
                # An editor counts a tab as one character, so the end of the area is unknown.
                code = line[7:72] if not tabbed else line[7:]
                if code[:4].strip():
                    self.area_a.add(number)
                if mark == "-":
                    joined = True
                    if quote:
                        code = code.lstrip()[1:]
                        previous = parts[-1]
                        parts[-1] = previous.ljust(self.width)
                        size += len(parts[-1]) - len(previous)
                        start = quote
                    else:
                        code = code.lstrip()
                        previous = parts[-1] if parts else ""
                        if parts:
                            parts[-1] = previous.rstrip()
                            size -= len(previous) - len(parts[-1])
                        start = ""
            if not free and joined and quote:
                still, text = open_quote(start + code)
                text = text[1:]
            else:
                still, text = open_quote(code)
            if not joined:
                parts.append("\n")
                size += 1
            if not still:
                text = text.rstrip()
            starts.append(size)
            numbers.append(number)
            parts.append(text)
            self.width = 65 if not joined else 65 - (72 - 7 - len(code))
            size += len(text)
            quote = still
        return "".join(parts), starts, numbers

    def lex(self, text, starts, numbers):
        at, picture, pseudo = 0, 0, None
        glued = False

        def place(offset):
            return numbers[max(bisect.bisect_right(starts, offset) - 1, 0)] if numbers else 1

        while at < len(text):
            if picture:
                found = re.compile(r"\s*(?:IS\s+)?(\S+)", re.I).match(text, at)
                picture = 0
                if found:
                    value = found[1].rstrip(".,;")
                    yield Token("s", value, "", self.name, place(found.start(1)), value)
                    at = found.start(1) + len(value)
                    glued = True
                    continue
            found = LEXER.match(text, at)
            at = found.end()
            kind = found.lastgroup
            if kind == "space":
                glued = False
                continue
            value, line = found[0], place(found.start())
            if kind == "pseudo":
                end = text.find("==", at)
                end = len(text) if end < 0 else end
                inner = list(self.lex(text[at:end], *self.shift(starts, numbers, at, end)))
                yield Token("=", inner, "", self.name, line, "", glued)
                at = end + 2
            elif kind == "text":
                yield Token("s", value, "", self.name, line, value, glued)
            elif kind == "period":
                yield Token(".", ".", ".", self.name, line, ".", glued)
            elif kind in ("word", "number"):
                value = value.rstrip("-") if kind == "word" else value
                at = found.start() + len(value)
                yield Token("w", value, upper(value), self.name, line, value, glued)
                picture = upper(value) in ("PIC", "PICTURE")
            else:
                yield Token("p", value, value, self.name, line, value, glued)
            glued = True

    @staticmethod
    def shift(starts, numbers, first, last):
        low = max(bisect.bisect_right(starts, first) - 1, 0)
        high = bisect.bisect_right(starts, last)
        return [max(start - first, 0) for start in starts[low:high]], numbers[low:high]


def literal(token):
    text = token.text
    mark = min((text.find(quote) for quote in "\"'" if quote in text), default=-1)
    if mark < 0:
        return None
    quote = text[mark]
    return text[mark + 1:].removesuffix(quote).replace(quote * 2, quote)


class Tree:
    def __init__(self, root, copies, skips):
        self.root, self.files, self.members = root, [], collections.defaultdict(list)
        for folder, folders, names in os.walk(root):
            folders[:] = sorted(name for name in folders if name != ".git")
            for name in sorted(names):
                path = os.path.relpath(os.path.join(folder, name), root)
                if any(fnmatch.fnmatch(path, skip) for skip in skips):
                    continue
                self.files.append(path)
                stem, extension = os.path.splitext(name)
                if extension.lower() in MEMBERS:
                    self.members[upper(stem)].append(path)
        self.copies = [os.path.relpath(path, root) for pattern in copies for path in sorted(glob.glob(os.path.join(root, pattern)))]
        self.sources = {}

    def source(self, name, free=None):
        key = name, free
        if key not in self.sources:
            self.sources[key] = Source(os.path.join(self.root, name), name, free)
        return self.sources[key]

    def member(self, name, including):
        """Files that a COPY means: the own folder, then the stated folders, then the whole tree."""
        stem = os.path.basename(name)
        found = self.members.get(upper(stem), []) or self.members.get(upper(os.path.splitext(stem)[0]), [])
        found = [path for path in found if path != including]
        copybooks = [path for path in found if os.path.splitext(path)[1] and not path.lower().endswith(PROGRAMS)]
        found = copybooks or found
        if len(found) < 2:
            return found
        for folder in [os.path.dirname(including), *self.copies]:
            near = [path for path in found if os.path.dirname(path) == folder]
            if near:
                return near[:1]
        return found


class Item:
    __slots__ = ("kind", "name", "written", "file", "line", "last", "level", "parent", "area", "value", "redefines",
                 "shared", "global_", "id")

    def __init__(self, **values):
        for key in self.__slots__:
            setattr(self, key, values.get(key))


class Program:
    def __init__(self, name, file, line, parent):
        self.name, self.file, self.line, self.last, self.parent = name, file, line, line, parent
        self.children, self.common = [], False
        self.data, self.names = [], collections.defaultdict(list)
        self.labels, self.label_names = [], collections.defaultdict(list)
        self.stores = collections.defaultdict(list)
        self.pending, self.calls = [], []
        self.cursors, self.functions = {}, set()

    def add(self, item):
        item.id = len(self.data)
        self.data.append(item)
        self.names[upper(item.name)].append(item)
        return item


class Label:
    def __init__(self, kind, name, file, line, section, order):
        self.kind, self.name, self.file, self.line, self.section, self.order, self.last = kind, name, file, line, section, order, line


Reference = collections.namedtuple("Reference", "token qualifiers role owner verb")


class Reader:
    def __init__(self, tree, dump):
        self.tree, self.dump = tree, dump
        self.decls, self.uses, self.unresolved = set(), set(), set()
        self.programs, self.known = [], collections.defaultdict(list)
        self.transactions, self.maps, self.resources = {}, {}, {}
        self.tables, self.procs = collections.defaultdict(list), collections.defaultdict(list)
        self.reading = None
        self.table_uses, self.jobs, self.foreign = [], [], collections.defaultdict(list)

    # Text manipulation ---------------------------------------------------------------------------

    def expand(self, source, chain, replacing=()):
        """The tokens with their copybooks. As in GnuCOBOL one pass sees the rules of all COPY around a word, outer ones first."""
        out, tokens, at = [], source.tokens, 0
        rules, fresh = [], 0

        def flush():
            nonlocal fresh
            if replacing or rules:
                out[fresh:] = self.replace(out[fresh:], [*replacing, *rules])
            fresh = len(out)

        while at < len(tokens):
            token = tokens[at]
            if token.kind == "w" and token.up == "COPY" and at + 1 < len(tokens) and tokens[at + 1].kind in "ws":
                flush()
                at = self.copy(source, tokens, at, chain, out, replacing)
                fresh = len(out)
                continue
            if token.kind == "w" and token.up == "REPLACE":
                end = self.period(tokens, at)
                flush()
                if tokens[at + 1].up == "OFF":
                    rules = []
                    at = end + 1
                    continue
                if any(inner.kind == "=" for inner in tokens[at:end]):
                    rules = self.rules(tokens[at + 1:end])
                    at = end + 1
                    continue
            if token.up == "EXEC" and tokens[at + 1].up == "SQL" and tokens[at + 2].up == "INCLUDE":
                name = tokens[at + 3]
                flush()
                self.include("include", name, literal(name) if name.kind == "s" else name.text, chain, out, ())
                fresh = len(out)
                while at < len(tokens) and tokens[at].up != "END-EXEC":
                    at += 1
                at += 1
                if out and at < len(tokens) and tokens[at].kind == ".":
                    at += 1
                continue
            out.append(token)
            at += 1
        flush()
        return out

    @staticmethod
    def period(tokens, at):
        while at < len(tokens) and tokens[at].kind != ".":
            at += 1
        return at

    @staticmethod
    def rules(tokens):
        """`[LEADING|TRAILING] a BY b` pairs."""
        rules, at = [], 0
        while at < len(tokens):
            mode = ""
            if tokens[at].up in ("LEADING", "TRAILING"):
                mode = tokens[at].up
                at += 1
            sides = []
            for _ in range(2):
                if at >= len(tokens):
                    return rules
                if tokens[at].kind == "=":
                    side, at = tokens[at].text, at + 1
                else:
                    side, at = [tokens[at]], at + 1
                    while at + 1 < len(tokens) and tokens[at].up in ("OF", "IN"):
                        side, at = side + tokens[at:at + 2], at + 2
                    if at < len(tokens) and tokens[at].text == "(":
                        depth = 0
                        while at < len(tokens):
                            depth += {"(": 1, ")": -1}.get(tokens[at].text, 0)
                            side.append(tokens[at])
                            at += 1
                            if depth == 0:
                                break
                sides.append(side)
                if len(sides) == 1 and at < len(tokens) and tokens[at].up == "BY":
                    at += 1
            rules.append((mode, sides[0], sides[1]))
        return rules

    @staticmethod
    def replace(tokens, rules):
        out, at, joined = [], 0, False

        def same(left, right):
            return left.kind == right.kind and (left.up == right.up if left.kind != "s" else left.text == right.text)

        while at < len(tokens):
            token = tokens[at]
            done = False
            for mode, old, new in rules:
                if mode:
                    part = "".join(piece.up for piece in old)
                    if token.kind == "w" and part and (token.up.startswith(part) if mode == "LEADING" else token.up.endswith(part)):
                        text = "".join(piece.text for piece in new)
                        text = text + token.text[len(part):] if mode == "LEADING" else token.text[:-len(part)] + text
                        out.append(token._replace(text=text, up=upper(text)))
                        at, done = at + 1, True
                        break
                elif old and len(old) <= len(tokens) - at and all(same(a, b) for a, b in zip(tokens[at:], old)):
                    for index, piece in enumerate(new):
                        out.append(piece._replace(file=token.file, line=token.line, written=token.text if index == 0 else "",
                                                  glued=token.glued if index == 0 else piece.glued))
                    at, done, joined = at + len(old), True, True
                    break
            if not done:
                out.append(token)
                at += 1
        if not joined:
            return out
        # `:TAG:-NAME` and `(TAG)-NAME` become one word once the tag is a word.
        merged = []
        for token in out:
            if merged and token.glued and merged[-1].kind == "w" and (token.kind == "w" or token.text == "-"):
                last = merged[-1]
                text = last.text + token.text
                merged[-1] = last._replace(text=text, up=upper(text), written=last.written + token.written)
            else:
                merged.append(token)
        return merged

    def copy(self, source, tokens, at, chain, out, outer):
        name = tokens[at + 1]
        end = self.period(tokens, at)
        # Text in a comment paragraph or a sentence that merely holds the word has no member name.
        rules, scan = (), at + 2
        if scan + 1 < len(tokens) and tokens[scan].up in ("OF", "IN"):
            scan += 2
        if scan < len(tokens) and tokens[scan].up == "SUPPRESS":
            scan += 1
        if scan < len(tokens) and tokens[scan].up == "REPLACING":
            rules = self.rules(tokens[scan + 1:end])
        elif scan < len(tokens) and tokens[scan].kind != ".":
            end = scan - 1
        self.include("copy", name, literal(name) if name.kind == "s" else name.text, chain, out, [*outer, *rules])
        return end + 1

    def include(self, form, token, name, chain, out, rules):
        found = self.tree.member(name, token.file)
        state = "external" if not found else "exact" if len(found) == 1 else "ambiguous"
        for path in found or [""]:
            self.includes.append((form, token, state, path, name))
        if found and found[0] not in chain:
            source = self.tree.source(found[0], self.free)
            out.extend(self.expand(source, chain + (found[0],), rules))

    # Structure -----------------------------------------------------------------------------------

    def declare(self, kind, file, line, last, name, written, program, parent):
        self.decls.add((kind, file, line, last, name, written or name, program, parent))

    def use(self, form, token, owner, state, target="", target_line=0, target_name="", detail=""):
        file, line = (token.file, token.line) if isinstance(token, Token) else token
        # The owner of text in a copybook is a label of the copybook, else the copybook itself.
        holder = owner if owner is not None and owner.file == file else None
        if holder is None and self.reading is not None and isinstance(token, Token):
            # Text behind a COPY that brought a label: the place decides, as in any other file.
            holder = self.holder([self.reading], token)
        self.uses.add((form, file, line, holder.line if holder else 0, holder.name if holder else "", state, target, target_line,
                       target_name, detail))

    def read_program(self, path):
        source = self.tree.source(path)
        self.free, self.includes = source.free, []
        tokens = self.expand(source, (path,))
        tokens = self.blocks(tokens)
        self.stack, before = [], len(self.programs)
        self.structure(path, source, tokens)
        own = self.programs[before:]
        for form, token, state, target, name in self.includes:
            self.use(form, token, self.holder(own, token), state, target, 1 if target else 0, upper(name))
        if self.dump:
            self.write_text(path, tokens)

    def holder(self, programs, token):
        best = None
        for program in programs:
            for owner in [program, *program.labels]:
                if owner.file == token.file and owner.line <= token.line <= owner.last and (best is None or owner.line >= best.line):
                    best = owner
        return best

    @staticmethod
    def blocks(tokens):
        """`EXEC .. END-EXEC` as one token."""
        out, at = [], 0
        while at < len(tokens):
            if tokens[at].up in ("EXEC", "EXECUTE") and at + 1 < len(tokens) and tokens[at + 1].up in ("SQL", "CICS", "DLI", "HTML", "JAVA"):
                end = at + 1
                while end < len(tokens) and tokens[end].up != "END-EXEC":
                    end += 1
                out.append(Token("x", tokens[at + 1:end], tokens[at + 1].up, tokens[at].file, tokens[at].line, ""))
                at = end + 1
            else:
                out.append(tokens[at])
                at += 1
        return out

    def structure(self, path, source, tokens):
        at, division, program = 0, "", None
        last_line = source.count
        size = len(tokens)

        def up(index):
            return tokens[index].up if index < size and tokens[index].kind == "w" else ""

        def close(line):
            nonlocal program
            if program is None:
                return
            program.last = line
            self.finish_labels(program, line)
            program = program.parent

        while at < size:
            token = tokens[at]
            if up(at) in HEADERS and up(at + 1) == "DIVISION":
                division = {"ID": "IDENTIFICATION"}.get(token.up, token.up)
                if division == "PROCEDURE":
                    at = self.procedure_header(program, tokens, at)
                else:
                    at = self.period(tokens, at) + 1
                if division == "PROCEDURE" and program is not None:
                    at = self.procedure(program, tokens, at)
                elif division == "DATA" and program is not None:
                    at = self.data(program, tokens, at)
                elif division == "ENVIRONMENT" and program is not None:
                    at = self.environment(program, tokens, at)
                continue
            if up(at) in ("PROGRAM-ID", "FUNCTION-ID"):
                at += 1
                while at < size and tokens[at].kind == ".":
                    at += 1
                name = tokens[at]
                text = literal(name) if name.kind == "s" else name.text
                program = Program(text, name.file, name.line, program)
                program.function = token.up == "FUNCTION-ID"
                self.programs.append(program)
                if program.parent:
                    program.parent.children.append(program)
                end = self.period(tokens, at)
                program.common = any(up(index) == "COMMON" for index in range(at, end))
                at = end + 1
                continue
            if up(at) == "END" and up(at + 1) in ("PROGRAM", "FUNCTION"):
                close(token.line)
                at = self.period(tokens, at) + 1
                continue
            if up(at) in COMMENT_PARAGRAPHS and at + 1 < size and tokens[at + 1].kind == ".":
                # Free text up to the next header at the start of a line.
                at += 2
                while at < size and not (up(at) in HEADERS and up(at + 1) == "DIVISION" or up(at) in COMMENT_PARAGRAPHS
                                         and tokens[at + 1].kind == "."):
                    at += 1
                continue
            at += 1
        while program is not None:
            close(last_line)
        del division, path

    def boundary(self, tokens, at):
        word, following = tokens[at].up, tokens[at + 1].up if at + 1 < len(tokens) else ""
        return tokens[at].kind == "w" and (word in HEADERS and following == "DIVISION" or word in ("PROGRAM-ID", "FUNCTION-ID")
                                           or word == "END" and following in ("PROGRAM", "FUNCTION"))

    def environment(self, program, tokens, at):
        while at < len(tokens) and not self.boundary(tokens, at):
            if tokens[at].up == "FUNCTION" and tokens[at + 1].kind == "w":
                program.functions.add(tokens[at + 1].up)
            if tokens[at].up == "SELECT" and tokens[at].kind == "w":
                end = self.period(tokens, at)
                scan = at + 1 + (tokens[at + 1].up == "OPTIONAL")
                name = tokens[scan]
                item = program.add(Item(kind="file", name=name.text, written=name.written, file=name.file, line=name.line,
                                        last=tokens[end - 1].line, level=0, area="FILE"))
                role = ""
                for index in range(scan + 1, end):
                    word = tokens[index]
                    if word.kind != "w":
                        continue
                    if word.up in ("ASSIGN", "STATUS", "KEY"):
                        role = word.up
                    elif word.up in ("ALTERNATE", "ORGANIZATION", "ACCESS", "RESERVE", "PADDING", "LOCK", "SHARING"):
                        role = ""
                    elif role == "ASSIGN" and word.up not in WORDS and word.up not in ("DISK", "KEYBOARD", "DISPLAY"):
                        item.value = word.text
                        role = "ASSIGNED"
                        self.refer(program, word, [], READ, None, "ASSIGN")
                    elif role in ("STATUS", "KEY") and word.up not in WORDS:
                        qualifiers, _ = self.qualifiers(tokens, index)
                        if tokens[index - 1].up not in ("OF", "IN"):
                            self.refer(program, word, qualifiers, WRITE if role == "STATUS" else READ, None, "SELECT")
                    if role == "ASSIGN" and tokens[index].kind == "s":
                        item.value = literal(tokens[index])
                at = end
            at += 1
        return at

    @staticmethod
    def qualifiers(tokens, at):
        found, at = [], at + 1
        while at + 1 < len(tokens) and tokens[at].up in ("OF", "IN") and tokens[at + 1].kind == "w":
            found.append(tokens[at + 1])
            at += 2
        return found, at

    def refer(self, program, token, qualifiers, role, owner, verb):
        program.pending.append(Reference(token, qualifiers, role, owner, verb))

    def data(self, program, tokens, at):
        area, stack, record_of = "", [], None
        size = len(tokens)
        previous = None
        while at < size and not self.boundary(tokens, at):
            token = tokens[at]
            if token.kind == "x":
                self.block(program, token, program)
                at += 1
                continue
            if token.kind == ".":
                at += 1
                continue
            following = tokens[at + 1].up if at + 1 < size else ""
            if following == "SECTION":
                area, stack, record_of = token.up, [], None
                at = self.period(tokens, at) + 1
                continue
            end = self.period(tokens, at)
            for index in range(at, end):
                if tokens[index].kind == "x" or self.boundary(tokens, index):
                    end = index
                    break
            if token.up in ("FD", "SD", "RD", "CD") and end > at + 1:
                name = tokens[at + 1]
                found = [item for item in program.names.get(name.up, []) if item.kind == "file"]
                if found:
                    # The SELECT declares the file, the FD describes it.
                    self.uses.add(("fd", name.file, name.line, program.line if program.file == name.file else 0,
                                   program.name if program.file == name.file else "", "exact", found[0].file, found[0].line, found[0].name, ""))
                    record_of = found[0]
                else:
                    record_of = program.add(Item(kind="file", name=name.text, written=name.written, file=name.file, line=name.line,
                                                 last=name.line, level=0, area="FILE"))
                for index in range(at + 2, end):
                    if tokens[index].kind == "w" and tokens[index].up not in WORDS and tokens[index - 1].up in ("ON", "RECORD", "IS", "ARE", "RECORDS"):
                        self.refer(program, tokens[index], [], READ, None, "FD")
                stack = []
            elif token.kind == "w" and re.fullmatch(r"\d{1,2}", token.text):
                previous = self.item(program, tokens, at, end, area, stack, record_of, previous)
            at = end + (end < size and tokens[end].kind == ".")
        return at

    CLAUSES = set("""PIC PICTURE VALUE VALUES REDEFINES OCCURS USAGE COMP COMP-1 COMP-2 COMP-3 COMP-4 COMP-5 COMP-6 COMP-X COMPUTATIONAL COMPUTATIONAL-3
    BINARY PACKED-DECIMAL DISPLAY SIGN JUSTIFIED JUST BLANK SYNC SYNCHRONIZED EXTERNAL GLOBAL IS INDEX POINTER BINARY-LONG BINARY-CHAR
    BINARY-SHORT BINARY-DOUBLE BINARY-LONG-LONG FLOAT-LONG FLOAT-SHORT RENAMES BASED ANY LINE COLUMN COL FROM TO USING CONSTANT TYPE LIKE FUNCTION-POINTER PROCEDURE-POINTER""".split())

    def item(self, program, tokens, at, end, area, stack, record_of, previous):
        level, scan = int(tokens[at].text), at + 1
        name = tokens[scan] if scan < end else None
        named = name is not None and name.kind == "w" and name.up not in self.CLAUSES and name.up != "FILLER"
        if name is not None and (named or name.up == "FILLER"):
            scan += 1
        if level == 88:
            parent = previous
        elif level in (66, 77, 78):
            parent = None
            stack.clear()
        else:
            while stack and stack[-1].level >= level:
                stack.pop()
            parent = stack[-1] if stack else record_of
        kind = {88: "condition", 78: "constant", 66: "renames"}.get(level, "data")
        words = [token.up if token.kind == "w" else "" for token in tokens[at:end]]
        if "CONSTANT" in words[:4]:
            kind = "constant"
        item = Item(kind=kind if named else "filler", name=name.text if named else "FILLER", written=name.written if named else "",
                    file=tokens[at].file, line=tokens[at].line, last=max((token.line for token in tokens[at:end] if token.file == tokens[at].file),
                                                                        default=tokens[at].line),
                    level=level, parent=parent, area=area, shared="EXTERNAL" in words or area == "LINKAGE", global_="GLOBAL" in words)
        if named:
            item.file, item.line = name.file, name.line
        program.add(item)
        role = ""
        for index in range(scan, end):
            token = tokens[index]
            word = token.up if token.kind == "w" else ""
            if word in ("VALUE", "VALUES"):
                role = "VALUE"
            elif word == "REDEFINES" and index + 1 < end:
                target = [other for other in program.names.get(tokens[index + 1].up, []) if other is not item and other.level == level]
                item.redefines = target[-1] if target else None
                if target:
                    program.pending.append(("redefines", tokens[index + 1], target[-1], item))
                role = "done"
            elif word in ("DEPENDING", "KEY", "RENAMES", "INDEXED", "LIKE", "THRU", "THROUGH") and role != "VALUE":
                role = word
            elif word in ("PIC", "PICTURE", "USAGE", "OCCURS"):
                role = word
            elif word in self.CLAUSES and word not in ("IS",):
                role = ""
            elif token.kind == "s" and role == "VALUE" and item.value is None:
                item.value = literal(token)
            elif word and word not in WORDS and not re.fullmatch(r"[+-]?[\d.]+", word) and role != "done":
                if role == "INDEXED":
                    program.add(Item(kind="index", name=token.text, written=token.written, file=token.file, line=token.line,
                                     last=token.line, level=49, parent=item, area=area))
                elif tokens[index - 1].up not in ("OF", "IN") or tokens[index - 2].up in ("LENGTH", "ADDRESS"):
                    qualifiers, _ = self.qualifiers(tokens, index)
                    if role in ("DEPENDING", "KEY", "RENAMES", "THRU", "THROUGH", "LIKE", "VALUE", "OCCURS") or area == "SCREEN":
                        self.refer(program, token, qualifiers, WRITE if area == "SCREEN" and tokens[index - 1].up in ("TO", "USING") else READ,
                                   None, "DATA")
        if level not in (66, 77, 78, 88):
            stack.append(item)
        return previous if level == 88 else item

    def procedure_header(self, program, tokens, at):
        end = self.period(tokens, at)
        if program is not None:
            for index in range(at + 2, end):
                if tokens[index].kind == "w" and tokens[index].up not in WORDS:
                    self.refer(program, tokens[index], [], READ, None, "PROCEDURE")
        return end + 1

    # Procedure division ----------------------------------------------------------------------------

    def finish_labels(self, program, last):
        for index, label in enumerate(program.labels):
            rest = [other for other in program.labels[index + 1:] if label.kind == "paragraph" or other.kind == "section"]
            follower = next((other for other in rest if other.file == label.file), None)
            if follower:
                label.last = max(follower.line - 1, label.line)
            elif label.file == program.file:
                label.last = max(last, label.line)
            else:
                label.last = max(self.tree.source(label.file, self.free).count, label.line)

    def procedure(self, program, tokens, at):
        size = len(tokens)
        section = paragraph = None
        starts = True
        self.replies = []
        while at < size and not self.boundary(tokens, at):
            token = tokens[at]
            if token.kind == ".":
                starts = True
                at += 1
                continue
            following = tokens[at + 1] if at + 1 < size else None
            if starts and token.kind == "w" and following is not None:
                if token.up in ("DECLARATIVES",) or token.up == "END" and following.up == "DECLARATIVES":
                    at = self.period(tokens, at) + 1
                    continue
                if following.up == "SECTION" and following.kind == "w":
                    section, paragraph = Label("section", token.text, token.file, token.line, None, len(program.labels)), None
                    section.written = token.written
                    program.labels.append(section)
                    program.label_names[token.up].append(section)
                    at = self.period(tokens, at) + 1
                    continue
                if following.kind == "." and token.up not in VERBS and token.up not in ("END-EXEC", "EJECT", "SKIP1", "SKIP2", "SKIP3"):
                    paragraph = Label("paragraph", token.text, token.file, token.line, section, len(program.labels))
                    paragraph.written = token.written
                    program.labels.append(paragraph)
                    program.label_names[token.up].append(paragraph)
                    at += 2
                    continue
            starts = False
            owner = paragraph or section or program
            if token.kind == "x":
                self.block(program, token, owner)
                at += 1
                continue
            end = at + 1
            while end < size and tokens[end].kind not in ".x" and not (
                    tokens[end].kind == "w" and tokens[end].up in VERBS and not self.operand(tokens, end)):
                end += 1
            self.statement(program, token, tokens[at + 1:end], owner)
            at = end
        return at

    @staticmethod
    def operand(tokens, at):
        """Verbs that stand inside of another statement."""
        word, previous = tokens[at].up, tokens[at - 1].up
        return (word == "EXIT" and previous == "UNTIL" or word == "PERFORM" and previous == "EXIT" and tokens[at - 2].up != "UNTIL" or word in ("START", "NEXT") and previous in ("READ", "SEARCH")
                or word == "NEXT" and tokens[at + 1].up in ("RECORD", "INTO") or word == "RETURN" and previous == "EXIT"
                or previous == "FUNCTION" or word == "DELETE" and previous == "FILE"
                or word == "SEARCH" and previous == "FUNCTION" or word == "ENTRY" and previous in ("TO",) or word == "STOP" and previous == "UNTIL")

    def statement(self, program, verb, tokens, owner):
        word = verb.up
        if word == "EXIT":
            # Nothing but `EXIT PERFORM CYCLE` and its likes: other words mean that this reader lost its place.
            for token in tokens:
                if token.up not in ("PERFORM", "CYCLE", "PARAGRAPH", "SECTION", "PROGRAM", "FUNCTION", "METHOD", "RETURNING", "GIVING"):
                    self.unresolved.add((token.file, token.line, token.text, "EXIT", program.name))
            return
        if word == "PERFORM":
            tokens = self.perform(program, tokens, owner)
        elif word == "GO":
            while tokens and tokens[0].up == "TO":
                tokens = tokens[1:]
            while tokens and tokens[0].kind == "w" and tokens[0].up != "DEPENDING":
                tokens = self.label(program, "go to", tokens, owner)
        elif word == "ALTER":
            while tokens and tokens[0].kind == "w":
                tokens = self.label(program, "alter", tokens, owner)
                while tokens and tokens[0].up in ("TO", "PROCEED"):
                    tokens = tokens[1:]
                if tokens and tokens[0].kind == "w":
                    tokens = self.label(program, "alter to", tokens, owner)
        elif word in ("SORT", "MERGE"):
            for index, token in enumerate(tokens):
                if token.up == "PROCEDURE" and tokens[index - 1].up in ("INPUT", "OUTPUT"):
                    rest = tokens[index + 1:]
                    if rest and rest[0].up == "IS":
                        rest = rest[1:]
                    rest = self.perform(program, rest, owner, "sort procedure")
                    tokens = tokens[:index - 1] + rest
                    self.statement(program, verb, tokens, owner)
                    return
        elif word in ("CALL", "CANCEL") and tokens:
            target = tokens[0]
            if target.kind == "s":
                program.calls.append((word.lower(), target, literal(target), owner, None))
                tokens = tokens[1:]
            elif target.kind == "w":
                qualifiers, _ = self.qualifiers(tokens, 0)
                program.calls.append((word.lower(), target, None, owner, qualifiers))
        elif word == "ENTRY" and tokens and tokens[0].kind == "s":
            name = literal(tokens[0])
            self.declare("entry", tokens[0].file, tokens[0].line, tokens[0].line, name, name, program.name, "")
            self.known[upper(name)].append((program, tokens[0].file, tokens[0].line, name))
        self.operands(program, verb, tokens, owner)

    def perform(self, program, tokens, owner, form="perform"):
        if not tokens or tokens[0].kind != "w" or tokens[0].up in ("UNTIL", "VARYING", "WITH", "TEST", "FOREVER", "FUNCTION"):
            return tokens
        qualifiers, after = self.qualifiers(tokens, 0)
        if after < len(tokens) and tokens[after].up == "TIMES" or re.fullmatch(r"\d+", tokens[0].text) and tokens[after:after + 1] and tokens[after].up == "TIMES":
            return tokens
        if after < len(tokens) and tokens[after].text == "(":
            return tokens
        first, tokens = tokens[0], tokens[after:]
        last = None
        if tokens and tokens[0].up in ("THRU", "THROUGH") and len(tokens) > 1:
            last_qualifiers, after = self.qualifiers(tokens, 1)
            last = tokens[1], last_qualifiers
            tokens = tokens[after:]
        program.pending.append(("range", form, (first, qualifiers), last, owner))
        return tokens

    def label(self, program, form, tokens, owner):
        qualifiers, after = self.qualifiers(tokens, 0)
        program.pending.append(("range", form, (tokens[0], qualifiers), None, owner))
        return tokens[after:]

    def operands(self, program, verb, tokens, owner):
        word, role, depth, index = verb.up, READ, 0, 0
        if word == "SET":
            for before, token in zip(tokens, tokens[1:]):
                if before.up == "ENTRY" and token.kind == "s":
                    program.calls.append(("set entry", token, literal(token), owner, None))
        ups = [token.up if token.kind == "w" else token.text if token.kind == "p" else "" for token in tokens]
        giving = "GIVING" in ups
        role = {"COMPUTE": WRITE, "SET": WRITE, "INITIALIZE": WRITE, "ACCEPT": WRITE, "WRITE": WRITE, "REWRITE": WRITE, "RELEASE": WRITE,
                "ALLOCATE": WRITE, "FREE": WRITE}.get(word, READ)
        if word == "INSPECT" and ("REPLACING" in ups or "CONVERTING" in ups):
            role = UPDATE
        if word in ("XML", "JSON") and "GENERATE" in ups[:1]:
            role = WRITE
        if word == "SET" and ("UP" in ups or "DOWN" in ups):
            role = UPDATE
        source = None
        if word == "MOVE" and tokens and ups[:1] != ["CORR"]:
            source = tokens[0]
        while index < len(tokens):
            token, up = tokens[index], ups[index]
            if token.kind == "p":
                depth += {"(": 1, ")": -1}.get(up, 0)
                if up == "=" and word == "COMPUTE" and depth == 0:
                    role = READ
                index += 1
                continue
            if token.kind != "w":
                index += 1
                continue
            if depth == 0 and self.known_word(program, token):
                role = self.next_role(word, up, role, giving, ups, index)
            following = ups[index + 1] if index + 1 < len(ups) else ""
            if up in ("LENGTH", "ADDRESS", "POINTER") and following == "OF":
                index += 2
                # The length of a field is read, whatever happens to the field.
                if up == "LENGTH" and index < len(tokens) and tokens[index].kind == "w":
                    qualifiers, after = self.qualifiers(tokens, index)
                    self.refer(program, tokens[index], qualifiers, READ, owner, word)
                    index = after
                continue
            if up == "DFHRESP" and following == "(" or up == "DFHVALUE" and following == "(":
                index += 4
                continue
            if up == "FUNCTION":
                index += 2
                if index - 1 < len(tokens) and tokens[index - 1].up in program.functions:
                    program.calls.append(("function", tokens[index - 1], tokens[index - 1].text, owner, None))
                continue
            if re.fullmatch(r"[+-]?\d*\.?\d+(?:[eE][+-]?\d*)?", token.text) or self.known_word(program, token):
                index += 1
                continue
            qualifiers, after = self.qualifiers(tokens, index)
            inner = READ if depth else role
            self.refer(program, token, qualifiers, inner, owner, word)
            if inner in (WRITE, UPDATE, PASS):
                kept = literal(source) if word == "MOVE" and source is not None and source.kind == "s" else source if word == "MOVE" and source is not None and source.kind == "w" else None
                program.stores[token.up].append((kept, qualifiers))
            index = after

    @staticmethod
    def known_word(program, token):
        return token.up not in program.names and (token.up in WORDS or token.up in VERBS)

    @staticmethod
    def next_role(verb, up, role, giving, ups, index):
        table = {
            "MOVE": {"TO": WRITE}, "ADD": {"TO": READ if giving else UPDATE, "GIVING": WRITE},
            "SUBTRACT": {"FROM": READ if giving else UPDATE, "GIVING": WRITE},
            "MULTIPLY": {"BY": READ if giving else UPDATE, "GIVING": WRITE},
            "DIVIDE": {"INTO": READ if giving else UPDATE, "BY": READ, "GIVING": WRITE, "REMAINDER": WRITE},
            "COMPUTE": {"EQUAL": READ}, "SET": {"TO": READ, "BY": READ}, "INITIALIZE": {"REPLACING": READ, "TO": READ},
            "ACCEPT": {"FROM": READ, "LINE": READ, "COLUMN": READ, "AT": READ, "WITH": READ},
            "STRING": {"INTO": WRITE, "POINTER": UPDATE}, "INSPECT": {"TALLYING": UPDATE, "FOR": READ, "REPLACING": READ, "CONVERTING": READ, "TO": READ},
            "UNSTRING": {"INTO": WRITE, "DELIMITER": WRITE, "COUNT": WRITE, "POINTER": UPDATE, "TALLYING": UPDATE},
            "READ": {"INTO": WRITE, "KEY": READ}, "RETURN": {"INTO": WRITE}, "WRITE": {"FROM": READ, "ADVANCING": READ, "AFTER": READ, "BEFORE": READ},
            "REWRITE": {"FROM": READ}, "RELEASE": {"FROM": READ}, "PERFORM": {"VARYING": WRITE, "FROM": READ, "UNTIL": READ, "BY": READ},
            "SEARCH": {"VARYING": WRITE, "AT": READ}, "CALL": {"USING": PASS, "REFERENCE": PASS, "VALUE": READ, "CONTENT": READ, "RETURNING": WRITE, "GIVING": WRITE},
            "XML": {"FROM": READ, "COUNT": WRITE}, "JSON": {"FROM": READ, "COUNT": WRITE, "INTO": WRITE}, "ALLOCATE": {"RETURNING": WRITE},
        }.get(verb, {})
        if verb == "PERFORM" and up == "AFTER":
            return WRITE if index and ups[index - 1] != "TEST" else role
        return table.get(up, role)

    def block(self, program, token, owner):
        """EXEC SQL, EXEC CICS, EXEC DLI."""
        inner = token.text[1:]
        if not inner:
            return
        if token.up == "SQL":
            self.sql(program, inner, owner, token)
        else:
            self.cics(program, inner, owner, token.up)

    def sql(self, program, tokens, owner, block):
        ups = [token.up if token.kind == "w" else token.text if token.kind == "p" else "" for token in tokens]
        verb = ups[0]
        if verb == "DECLARE" and "TABLE" in ups[1:6]:
            name = tokens[ups.index("TABLE") - 1]
            self.declare("sql table", name.file, name.line, name.line, name.up, name.text, program.name, "")
            self.tables[name.up].append(("declare", name.file, name.line))
            return
        select = verb
        if verb == "DECLARE" and "CURSOR" in ups:
            cursor = tokens[1]
            program.cursors[cursor.up] = cursor
            self.declare("cursor", cursor.file, cursor.line, max(token.line for token in tokens if token.file == cursor.file), cursor.text, cursor.written, program.name, "")
            select = "SELECT"
        elif verb in ("OPEN", "FETCH", "CLOSE"):
            index = next((place for place in range(1, len(tokens)) if ups[place] not in ("NEXT", "PRIOR", "FIRST", "LAST", "FROM")), None)
            if index is not None:
                program.pending.append(("cursor", tokens[index], owner))
        elif verb == "WHENEVER":
            for index, up in enumerate(ups):
                if up in ("GOTO", "PERFORM") or up == "TO":
                    rest = [token for token in tokens[index + 1:] if token.text != ":"]
                    if rest:
                        self.label(program, "sql whenever", rest, owner)
            return
        role, table_role = READ, None
        for index, up in enumerate(ups):
            if up == "INTO" and verb in ("SELECT", "FETCH"):
                role = WRITE
            elif up in ("FROM", "WHERE", "USING", "VALUES", "SET"):
                role = READ
            if up == ":" and index + 1 < len(tokens) and tokens[index + 1].kind == "w":
                name, qualifiers = tokens[index + 1], []
                if ups[index + 2:index + 3] and tokens[index + 2].kind == "." and index + 3 < len(tokens):
                    name, qualifiers = tokens[index + 3], [name]
                self.refer(program, name, qualifiers, role, owner, "SQL " + select)
                program.stores[name.up].append((None, qualifiers)) if role == WRITE else None
            named = None
            if up in ("FROM", "JOIN") and verb not in ("FETCH",):
                named, table_role = index + 1, WRITE if verb == "DELETE" and up == "FROM" and "SELECT" not in ups[:index] else READ
            elif up == "INTO" and verb == "INSERT" or up == "UPDATE" and index == 0:
                named, table_role = index + 1, WRITE
            while named is not None and named < len(tokens) and tokens[named].kind == "w":
                name = tokens[named]
                while named + 2 < len(tokens) and tokens[named + 1].kind == "." and tokens[named + 2].kind == "w":
                    named += 2
                    name = tokens[named]
                self.table_uses.append((table_role, name, owner))
                named += 1
                while named < len(tokens) and tokens[named].kind == "w" and ups[named] not in (
                        "WHERE", "SET", "ORDER", "GROUP", "JOIN", "INNER", "LEFT", "ON", "FOR", "WITH", "VALUES", "UNION", "FETCH", "SELECT", "HAVING"):
                    named += 1
                break
        del block

    WRITING = {"INTO", "RESP", "RESP2", "ABCODE", "SET", "NUMITEMS", "TOKEN", "FLENGTH"}

    def cics(self, program, tokens, owner, language):
        options, at, words = {}, 0, []
        while at < len(tokens):
            token = tokens[at]
            if at + 1 < len(tokens) and tokens[at + 1].text == "(" and token.kind == "w":
                depth, end = 0, at + 1
                while end < len(tokens):
                    depth += {"(": 1, ")": -1}.get(tokens[end].text if tokens[end].kind == "p" else "", 0)
                    if depth == 0:
                        break
                    end += 1
                options[token.up] = tokens[at + 2:end]
                at = end + 1
            else:
                words.append(token.up)
                at += 1
        verb = words[0] if words else tokens[0].up
        if language == "CICS":
            for key in ("PROGRAM",):
                value = options.get(key)
                if value and verb in ("LINK", "XCTL", "LOAD", "HANDLE", "RELEASE"):
                    qualifiers, _ = self.qualifiers(value, 0)
                    program.calls.append(("cics " + verb.lower(), value[0], literal(value[0]) if value[0].kind == "s" else None, owner, qualifiers))
            for key, form in (("TRANSID", "transaction"), ("MAP", "map"), ("MAPSET", "mapset"), ("FILE", "cics file"), ("DATASET", "cics file")):
                value = options.get(key)
                if value and verb in ("RETURN", "START", "SEND", "RECEIVE", "READ", "WRITE", "REWRITE", "DELETE", "STARTBR", "READNEXT", "READPREV", "ENDBR", "RESETBR", "UNLOCK"):
                    qualifiers, _ = self.qualifiers(value, 0)
                    detail = ("write " if verb in ("WRITE", "REWRITE", "DELETE") else "read ") if form == "cics file" else ""
                    program.calls.append((form, value[0], literal(value[0]) if value[0].kind == "s" else None, owner, qualifiers, detail.strip(),
                                          options.get("MAPSET", options.get("MAP"))))
            if verb == "HANDLE":
                labels = [options["LABEL"]] if "LABEL" in options else [value for key, value in options.items() if "ABEND" not in words and key != "PROGRAM"]
                for value in labels:
                    if value and value[0].kind == "w":
                        self.label(program, "cics handle", value, owner)
                if "ABEND" not in words:
                    return
        for key, value in options.items():
            if key == "LABEL":
                continue
            role = WRITE if key in self.WRITING or verb in ("ASKTIME", "ASSIGN", "INQUIRE") and key not in ("PROGRAM",) \
                or verb == "FORMATTIME" and key not in ("ABSTIME", "DATESEP", "TIMESEP") else READ
            if key == "LENGTH" and verb in ("RECEIVE", "READ", "READNEXT", "READPREV", "RETRIEVE", "READQ") or key == "RIDFLD" and verb in ("READNEXT", "READPREV"):
                role = UPDATE
            index = depth = 0
            while index < len(value):
                token = value[index]
                depth += {"(": 1, ")": -1}.get(token.text if token.kind == "p" else "", 0)
                if token.kind != "w" or re.fullmatch(r"\d+", token.text) or self.known_word(program, token):
                    length = token.up == "LENGTH" and index + 1 < len(value) and value[index + 1].up == "OF"
                    if token.up in ("DFHRESP", "DFHVALUE"):
                        break
                    index += 2 if length else 1
                    if length:
                        qualifiers, after = self.qualifiers(value, index)
                        self.refer(program, value[index], qualifiers, READ, owner, language + " " + verb)
                        index = after
                    continue
                qualifiers, after = self.qualifiers(value, index)
                self.refer(program, token, qualifiers, READ if depth else role, owner, language + " " + verb)
                if role != READ and depth == 0:
                    program.stores[token.up].append((None, qualifiers))
                index = after

    # Names -----------------------------------------------------------------------------------------

    @staticmethod
    def qualified(items, qualifiers):
        found = []
        for item in items:
            above, fits = item.parent, True
            for qualifier in qualifiers:
                while above is not None and upper(above.name) != qualifier.up:
                    above = above.parent
                if above is None:
                    fits = False
                    break
                above = above.parent
            if fits:
                found.append(item)
        return found

    def find(self, program, name, qualifiers):
        scope, first = program, True
        while scope is not None:
            items = self.qualified(scope.names.get(name, []), qualifiers)
            if not first:
                items = [item for item in items if self.global_(item)]
            if items:
                # `X` alone means the file of a SELECT, never its FD again.
                return items
            scope, first = scope.parent, False
        return []

    @staticmethod
    def global_(item):
        while item is not None:
            if item.global_:
                return True
            item = item.parent
        return False

    def find_label(self, program, token, qualifiers, owner):
        found = program.label_names.get(token.up, [])
        if qualifiers:
            return [label for label in found if label.section and upper(label.section.name) == qualifiers[0].up]
        if len(found) > 1:
            section = owner.section if isinstance(owner, Label) and owner.kind == "paragraph" else owner
            near = [label for label in found if label.section is section and label.kind == "paragraph"]
            return near or found
        return found

    def resolve(self, program):
        for entry in program.pending:
            if isinstance(entry, Reference):
                token, qualifiers, role, owner, verb = entry
                items = self.find(program, token.up, qualifiers)
                holder = owner or program
                if not items:
                    if token.up in WORDS or token.up in VERBS or verb in ("ASSIGN", "FD"):
                        continue
                    self.unresolved.add((token.file, token.line, token.text, verb, program.name))
                    continue
                self.data_use(role, token, holder, items, verb)
                for qualifier in qualifiers:
                    parents = []
                    for item in items:
                        above = item.parent
                        while above is not None and upper(above.name) != qualifier.up:
                            above = above.parent
                        if above is not None:
                            parents.append(above)
                    if parents:
                        self.data_use("qualifier", qualifier, holder, parents, verb)
            elif entry[0] == "redefines":
                self.data_use("redefines", entry[1], entry[3], [entry[2]], "DATA")
            elif entry[0] == "cursor":
                target = program.cursors.get(entry[1].up)
                if target:
                    self.use("cursor", entry[1], entry[2], "exact", target.file, target.line, target.text)
            elif entry[0] == "range":
                _, form, (first, qualifiers), last, owner = entry
                start = self.find_label(program, first, qualifiers, owner)
                self.label_use(program, form, first, owner, start)
                if last:
                    stop = self.find_label(program, *last, owner)
                    self.label_use(program, form + " thru", last[0], owner, stop)
                    if len(start) == len(stop) == 1:
                        for label in program.labels[start[0].order + 1:stop[0].order]:
                            self.use(form + " within", first, owner, "exact", label.file, label.line, label.name,
                                     f"{start[0].name} THRU {stop[0].name}")

    def label_use(self, program, form, token, owner, found):
        if not found:
            self.unresolved.add((token.file, token.line, token.text, form, program.name))
        for label in found:
            self.use(form, token, owner, "exact" if len(found) == 1 else "ambiguous", label.file, label.line, label.name)

    def data_use(self, role, token, owner, items, verb):
        places = {(item.file, item.line): item for item in items}
        for (file, line), item in sorted(places.items()):
            form = {"file": "file", "condition": "condition"}.get(item.kind, "")
            self.use(role + (" " + form if form else ""), token, owner, "exact" if len(places) == 1 else "ambiguous", file, line, item.name,
                     f"{verb} {item.kind}")

    def values(self, program, token, qualifiers, seen=()):
        """(every value is known, literals) of a variable that names a program, map or file."""
        items = self.find(program, token.up, qualifiers)
        if len(items) != 1 or items[0] in seen:
            return False, set()
        item, found, sure = items[0], set(), True
        if item.value is not None:
            found.add(item.value.strip())
        family, above = [], item.parent
        while above is not None and above.kind != "file":
            family.append(above)
            above = above.parent
        if item.shared or any(parent.shared or parent.redefines for parent in family) or item.redefines:
            sure = False
        if any(other.redefines is item or other.redefines in family for other in program.data):
            sure = False
        for parent in family:
            for _, stated in program.stores.get(upper(parent.name), []):
                if parent in self.find(program, upper(parent.name), stated):
                    sure = False
        for value, stated in program.stores.get(token.up, []):
            if item not in self.find(program, token.up, stated):
                continue
            if isinstance(value, str):
                found.add(value.strip())
            elif isinstance(value, Token) and value.up not in WORDS:
                known, more = self.values(program, value, [], (*seen, item))
                sure &= known
                found |= more
            elif isinstance(value, Token) and value.up in ("SPACES", "SPACE", "LOW-VALUES"):
                continue
            else:
                sure = False
        return sure and bool(found), found

    def call_targets(self, program, name):
        scope = program
        for child in program.children:
            if upper(child.name) == upper(name):
                return [(child, child.file, child.line, child.name)]
        while scope.parent is not None:
            scope = scope.parent
            for child in scope.children:
                if child.common and upper(child.name) == upper(name) and child is not program:
                    return [(child, child.file, child.line, child.name)]
        return self.known.get(upper(name), [])

    def link(self):
        for program in self.programs:
            if program.parent is None:
                self.known[upper(program.name)].append((program, program.file, program.line, program.name))
        for program in self.programs:
            self.reading = program
            self.program_decls(program)
            self.resolve(program)
            for call in program.calls:
                form, token, name, owner, qualifiers, *rest = call
                state, names = "exact", [name]
                if name is None:
                    sure, names = self.values(program, token, qualifiers)
                    state = "proven" if sure else "candidate"
                    if not names:
                        self.use(form, token, owner, "dynamic", "", 0, token.up, rest[0] if rest else "")
                for value in sorted(names):
                    if value:
                        self.target(program, form, token, value.strip(), owner, state, rest)
        self.reading = None
        for role, token, owner in self.table_uses:
            found = self.tables.get(token.up, [])
            created = [place for place in found if place[1] == token.file] or [place for place in found if place[0] == "create"] or found
            for place in sorted({place[1:] for place in created}):
                self.use(f"sql {role}", token, owner, "exact" if len(created) == 1 else "ambiguous", *place, token.up)
            if not created:
                self.use(f"sql {role}", token, owner, "external", "", 0, token.up)

    def target(self, program, form, token, name, owner, state, rest):
        detail = rest[0] if rest else ""
        if form in ("call", "cancel", "function", "set entry") or form.startswith("cics ") and form != "cics file":
            found = [place[1:] for place in self.call_targets(program, name)] or self.foreign.get(upper(name), [])
        elif form == "map":
            mapset = {literal(part) for part in (rest[1] or []) if part.kind == "s"}
            found = self.maps.get(upper(name), [])
            found = [place for place in found if place[3] in mapset] or found
            found = [place[:3] for place in found]
        elif form == "mapset":
            found = self.resources.get(("MAPSET", upper(name)), [])
        elif form == "transaction":
            found = self.resources.get(("TRANSACTION", upper(name)), [])
        else:
            found = self.resources.get(("FILE", upper(name)), [])
        found = sorted(set(found))
        if len(found) > 1:
            near = [place for place in found if os.path.dirname(place[0]) == os.path.dirname(token.file)]
            state = "ambiguous" if len(near) != 1 else state + " near"
            found = near if len(near) == 1 else found
        for file, line, label in found:
            self.use(form, token, owner, state, file, line, label, detail)
        if not found:
            self.use(form, token, owner, "external", "", 0, upper(name), detail)

    def program_decls(self, program):
        self.declare("function" if program.function else "program", program.file, program.line, program.last, program.name, program.name, "",
                     program.parent.name if program.parent else "")
        for label in program.labels:
            self.declare(label.kind, label.file, label.line, label.last, label.name, label.written, program.name if label.file == program.file else "",
                         label.section.name if label.section else "")
        for item in program.data:
            if item.kind != "filler":
                above = item.parent
                while above is not None and above.kind == "filler":
                    above = above.parent
                self.declare(item.kind, item.file, item.line, item.last, item.name, item.written, program.name if item.file == program.file else "",
                             above.name if above else "")

    def write_text(self, path, tokens):
        """Code without columns, comments and blocks: one line per token, `line<TAB>file<TAB>text`."""
        with open(os.path.join(self.dump, path.replace("/", "__") + ".tokens"), "w", encoding="utf-8") as out:
            for token in tokens:
                text = "CONTINUE" if token.kind == "x" else "" if token.kind == "=" else token.text
                out.write(f"{token.line}\t{token.file}\t{'x' if token.kind == 'x' else token.kind}\t{text}\n")

    # Job control, maps, definitions ------------------------------------------------------------------

    def bms(self, path):
        mapset = ""
        for number, line in enumerate(self.lines(path), 1):
            found = re.match(r"(\S+)\s+(DFHMSD|DFHMDI|DFHMDF)\b", line)
            if not found or line.startswith("*"):
                continue
            kind = {"DFHMSD": "mapset", "DFHMDI": "map", "DFHMDF": "map field"}[found[2]]
            self.declare(kind, path, number, number, found[1], found[1], "", mapset)
            if kind == "mapset":
                mapset = found[1]
                self.resources.setdefault(("MAPSET", upper(mapset)), []).append((path, number, mapset))
            elif kind == "map":
                self.maps.setdefault(upper(found[1]), []).append((path, number, found[1], mapset))

    def native(self, path):
        """Functions with C linkage and assembler programs that a CALL can name."""
        pattern = r"(\w\S*)\s+(?:CSECT|RSECT|AMODE|START)\b" if path.lower().endswith(".asm") else r"\s*(?:extern\s+\"C\"|EXTERN_DECL)\s+[\w\s*]*?(\w+)\s*\([^;]*$"
        for number, line in enumerate(self.lines(path), 1):
            found = re.match(pattern, line)
            if found and all(place[0] != path or upper(place[2]) != upper(found[1]) for place in self.foreign[upper(found[1])]):
                self.foreign[upper(found[1])].append((path, number, found[1]))

    def lines(self, path):
        with open(os.path.join(self.tree.root, path), encoding="latin-1") as handle:
            return [line.rstrip("\r\n") for line in handle]

    def csd(self, path):
        lines, kind, name, first = self.lines(path), "", "", 0
        for number, line in enumerate(lines, 1):
            if line.startswith("*"):
                continue
            found = re.search(r"\bDEFINE\s+(\w+)\s*\(\s*([^)\s]+)\s*\)", line, re.I)
            if found:
                kind, name, first = upper(found[1]), found[2], number
                if kind in ("FILE", "TRANSACTION", "PROGRAM", "MAPSET"):
                    self.declare("cics " + kind.lower(), path, number, number, name, name, "", "")
                    if kind != "PROGRAM" and kind != "MAPSET":
                        self.resources.setdefault((kind, upper(name)), []).append((path, number, name))
            for key, value in re.findall(r"\b(PROGRAM|DSNAME)\s*\(\s*([^)\s]+)\s*\)", line, re.I):
                if upper(key) == "PROGRAM":
                    self.jobs.append(("cics transaction" if kind == "TRANSACTION" else "cics program", path, number, name, first, value))
        del lines

    def sql_file(self, path):
        text = "\n".join(self.lines(path))
        for found in re.finditer(r"\bCREATE\s+TABLE\s+(?:[\w$#@]+\s*\.\s*)?([\w$#@]+)", text, re.I):
            line = text.count("\n", 0, found.start(1)) + 1
            self.declare("sql table", path, line, line, upper(found[1]), found[1], "", "")
            self.tables[upper(found[1])].append(("create", path, line))

    def jcl(self, path):
        """Statements with their continued lines; in-stream data belongs to the step before."""
        self.statements = []
        stream, end = False, "/*"
        step = (path, 0, "")
        lines = self.lines(path)
        name = os.path.splitext(os.path.basename(path))[0]
        steps, data, at = [], [], 0
        while at < len(lines):
            line, number = lines[at][:72], at + 1
            at += 1
            if stream:
                if line.startswith(end) or (line.startswith("//") and end == "/*"):
                    stream = False
                    if line.startswith("/*"):
                        continue
                else:
                    data.append((step, number, line))
                    continue
            if not line.startswith("//") or line.startswith("//*"):
                continue
            found = re.match(r"//(\S*)\s+(\S+)\s*(.*)", line)
            if not found:
                continue
            label, operation, operands = found[1], upper(found[2]), found[3]
            text = operands_only(operands)
            while text.endswith(",") and at < len(lines) and re.match(r"//\s+\S", lines[at][:72]) or open_text(text) and at < len(lines) and lines[at].startswith("//"):
                if lines[at].startswith("//*"):
                    at += 1
                    continue
                text += operands_only(lines[at][2:72].strip())
                at += 1
            if operation == "JOB":
                self.declare("job", path, number, len(lines), label, label, "", "")
            elif operation == "PROC":
                self.declare("proc", path, number, len(lines), label or name, label or name, "", "")
                self.procs[upper(label or name)].append((path, number, label or name))
            elif operation == "EXEC":
                step = path, number, label
                self.declare("step", path, number, at, label, label, "", "")
                program = re.search(r"(?:^|,)PGM=([^,\s]+)", text, re.I)
                proc = re.search(r"(?:^|,)PROC=([^,\s]+)", text, re.I) or (None if program else re.match(r"([\w$#@]+)(?:,|$|\s)", text))
                if program:
                    self.jobs.append(("jcl program", path, number, label, number, program[1]))
                    parameter = re.search(r"PARM=\(?'?(?:BMP|DLI|DBB),([\w$#@]+)", text, re.I)
                    if parameter and upper(program[1]).startswith("DFSRRC"):
                        self.jobs.append(("ims program", path, number, label, number, parameter[1]))
                elif proc:
                    self.jobs.append(("jcl proc", path, number, label, number, proc[1]))
            elif operation == "DD":
                if label and step[1]:
                    self.jobs.append(("dd file", path, number, step[2], step[1], label))
                if re.match(r"(\*|DATA)(?:,|\s|$)", text):
                    stream = True
                    limit = re.search(r"DLM=['\"]?([^'\",\s]+)", text)
                    end = limit[1] if limit else "/*"
                for value in re.findall(r"\bDSN(?:AME)?=([^,\s]+)", text):
                    member = re.search(r"\(([A-Z$#@][\w$#@]*)\)$", value, re.I)
                    if member:
                        self.jobs.append(("jcl member", path, number, step[2], step[1], member[1] + "\t" + value))
        for step, number, line in data:
            for value in re.findall(r"\bRUN\s+PROG(?:RAM)?\s*\(\s*([\w$#@]+)\s*\)", line, re.I):
                self.jobs.append(("tso program", path, number, step[2], step[1], value))
        del steps

    def link_jobs(self):
        runs = collections.defaultdict(list)
        for form, path, number, name, first, value in self.jobs:
            if form in ("jcl program", "ims program"):
                runs[path, first].extend(place[0] for place in self.known.get(upper(value), []))
            elif form == "tso program":
                runs[path, first].extend(place[0] for place in self.known.get(upper(value), []))
        owner = collections.namedtuple("Owner", "file line name")
        for form, path, number, name, first, value in self.jobs:
            value, _, dataset = value.partition("\t")
            holder = owner(path, first, name)
            key = upper(value)
            if form == "dd file":
                # The step runs a program whose SELECT is assigned to this name: `ASSIGN TO UT-S-ACCTREC`.
                found = sorted({(item.file, item.line, item.name) for program in runs[path, first] for item in program.data
                                if item.kind == "file" and item.value and upper(item.value).split("-")[-1] == key})
                if not found:
                    continue
            elif form == "jcl proc":
                found = [place for place in self.procs.get(key, []) if place[0] == path] or self.procs.get(key, [])
                found = found or [(file, 1, value) for file in self.tree.files if file.lower().endswith(JCL)
                                  and upper(os.path.splitext(os.path.basename(file))[0]) == key]
            elif form == "jcl member":
                # A source member: `&SYSUID..CBL(HELLO)`.
                if not re.search(r"\b(CBL|COBOL|COB|SOURCE|SRC|COPY|JCL|CNTL)\w*\(", dataset, re.I):
                    continue
                kinds = JCL if re.search(r"(JCL|CNTL)\w*\(", dataset, re.I) else PROGRAMS
                found = [(file, 1, value) for file in self.tree.files if file.lower().endswith(kinds)
                         and upper(os.path.splitext(os.path.basename(file))[0]) == key]
                found = [next(((place[1], place[2], place[3]) for places in self.known.values() for place in places if place[1] == file[0]), file) for file in found]
            else:
                found = [place[1:] for place in self.known.get(key, [])]
            found, state = sorted(set(found)), "exact"
            if len(found) > 1:
                lab = os.path.dirname(os.path.dirname(path))
                near = [place for place in found if place[0].startswith(lab + "/")]
                state, found = ("exact near", near) if len(near) == 1 else ("ambiguous", found)
            for file, line, label in found:
                self.use(form, (path, number), holder, state, file, line, label)
            if not found:
                self.use(form, (path, number), holder, "dynamic" if value.startswith("&") else "external", "", 0, key)


def operands_only(text):
    """Operands end at the first blank outside of quotes."""
    quoted = False
    for index, sign in enumerate(text):
        if sign == "'":
            quoted = not quoted
        elif sign == " " and not quoted:
            return text[:index]
    return text


def open_text(text):
    return text.count("'") % 2 == 1


def main():
    arguments, root, prefix, copies, skips, dump = sys.argv[1:], None, None, [], [], None
    while arguments:
        value = arguments.pop(0)
        if value == "--copy":
            copies.append(arguments.pop(0))
        elif value == "--skip":
            skips.append(arguments.pop(0))
        elif value == "--dump-text":
            dump = arguments.pop(0)
        elif root is None:
            root = os.path.realpath(value)
        else:
            prefix = value
    if prefix is None:
        sys.exit(__doc__)
    tree = Tree(root, copies, skips)
    reader = Reader(tree, dump)
    for path in tree.files:
        kind = os.path.splitext(path)[1].lower()
        if kind in PROGRAMS:
            reader.read_program(path)
        elif kind == ".bms":
            reader.bms(path)
        elif kind == ".csd":
            reader.csd(path)
        elif kind in (".ddl", ".sql"):
            reader.sql_file(path)
        elif kind in JCL:
            reader.jcl(path)
        elif kind in (".asm", ".c", ".cc", ".cpp"):
            reader.native(path)
    reader.link()
    reader.link_jobs()
    for name, rows in (("decls", reader.decls), ("uses", reader.uses), ("unresolved", reader.unresolved)):
        with open(f"{prefix}.{name}.tsv", "w", encoding="utf-8") as out:
            for row in sorted(rows, key=lambda row: tuple(str(cell).zfill(9) if isinstance(cell, int) else str(cell) for cell in row)):
                out.write("\t".join(str(cell) for cell in row) + "\n")
    count = collections.Counter((row[0], row[5]) for row in reader.uses)
    print(f"programs {len(reader.programs)}, declarations {len(reader.decls)}, uses {len(reader.uses)}, unresolved words {len(reader.unresolved)}")
    for (form, state), number in sorted(count.items()):
        print(f"  {form}\t{state}\t{number}")


main()
