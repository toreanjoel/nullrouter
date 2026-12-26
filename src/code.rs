//! Colours code in replies, for the terminal and the page. One small lexer
//! with a table of words per language: it knows comments, strings, numbers,
//! words and calls, which is most of what colour is good for.

/// What a piece of code is. The page's class names are the letters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Class {
    Plain,
    Comment,
    Keyword,
    Value, // true, nil, and types that come with the language
    Text,  // strings and numbers
    Call,
    Name, // keys, tags, properties
    Added,
    Removed,
}

use Class::*;

/// Class, its letter in the page, its colour (GitHub's dark theme), and
/// whether it is bold and italic.
const LOOK: [(Class, &str, u32, bool, bool); 8] = [
    (Comment, "c", 0x8b949e, false, true),
    (Keyword, "k", 0xff7b72, false, false),
    (Value, "v", 0x79c0ff, false, false),
    (Text, "s", 0xa5d6ff, false, false),
    (Call, "f", 0xd2a8ff, false, false),
    (Name, "n", 0x7ee787, false, false),
    (Added, "a", 0x56d364, false, false),
    (Removed, "r", 0xffa198, false, false),
];

pub fn style(c: Class) -> crate::text::Style {
    let Some((_, _, colour, bold, italic)) = LOOK.iter().find(|l| l.0 == c) else { return crate::text::fg(crate::text::FG) };
    crate::text::Style { bold: *bold, italic: *italic, ..crate::text::fg(*colour) }
}

pub fn letter(c: Class) -> Option<&'static str> {
    LOOK.iter().find(|l| l.0 == c).map(|l| l.1)
}

pub fn css() -> String {
    let rule = |(_, l, colour, _, italic): &(Class, &str, u32, bool, bool)| {
        format!(".chroma .{l}{{color:#{colour:06x}{}}}\n", if *italic { ";font-style:italic" } else { "" })
    };
    ".chroma{color:#e6edf3}\n".to_string() + &LOOK.iter().map(rule).collect::<String>()
}

struct Lang {
    names: &'static str,
    /// Comments to the end of the line.
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    /// Quotes that end on their line; long ones may span several.
    quotes: &'static str,
    long: &'static [&'static str],
    keywords: &'static str,
    values: &'static str,
}

const C: Option<(&str, &str)> = Some(("/*", "*/"));
const NO: &[&str] = &[];

const LANGS: &[Lang] = &[
    Lang { names: "go golang", line: &["//"], block: C, quotes: "\"'", long: &["`"],
        keywords: "break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var",
        values: "true false nil iota any bool byte complex64 complex128 error float32 float64 int int8 int16 int32 int64 rune string uint uint8 uint16 uint32 uint64 uintptr" },
    Lang { names: "rust rs", line: &["//"], block: C, quotes: "\"", long: NO,
        keywords: "as async await break const continue crate dyn else enum extern fn for if impl in let loop match mod move mut pub ref return self static struct super trait type unsafe use where while macro_rules",
        values: "true false Self None Some Ok Err bool char f32 f64 i8 i16 i32 i64 i128 isize str u8 u16 u32 u64 u128 usize String Vec Option Result Box" },
    Lang { names: "python py python3 py3 sage", line: &["#"], block: None, quotes: "\"'", long: &["\"\"\"", "'''"],
        keywords: "and as assert async await break class continue def del elif else except finally for from global if import in is lambda match case nonlocal not or pass raise return try while with yield",
        values: "True False None self cls int str float bool list dict set tuple bytes object" },
    Lang { names: "javascript js jsx mjs cjs react typescript ts tsx", line: &["//"], block: C, quotes: "\"'", long: &["`"],
        keywords: "abstract as async await break case catch class const continue debugger declare default delete do else enum export extends finally for from function get if implements import in instanceof interface keyof let namespace new of private protected public readonly return satisfies set static super switch throw try type typeof var void while with yield",
        values: "true false null undefined NaN Infinity this any boolean never number object string symbol unknown bigint" },
    Lang { names: "java kotlin kt kts scala groovy", line: &["//"], block: C, quotes: "\"'", long: &["\"\"\""],
        keywords: "abstract as assert break by case catch class companion const continue data default do else enum extends final finally for fun if implements import in inline instanceof interface internal is lateinit native new object open operator out override package private protected public record return sealed static super suspend switch synchronized throw throws transient try typealias val var void volatile when while yield",
        values: "true false null this it boolean byte char double float int long short Any Boolean Double Float Int List Long Map String Unit" },
    Lang { names: "c h c++ cpp cc cxx hpp arduino objective-c objc", line: &["//"], block: C, quotes: "\"'", long: NO,
        keywords: "alignas alignof asm auto break case catch class concept const consteval constexpr continue co_await co_return co_yield decltype default delete do else enum explicit export extern final for friend goto if inline mutable namespace new noexcept operator override private protected public register requires restrict return sizeof static static_assert static_cast struct switch template throw try typedef typename union using virtual volatile while #include #define #if #ifdef #ifndef #else #elif #endif #pragma #undef",
        values: "true false nullptr NULL this bool char double float int int8_t int16_t int32_t int64_t long short signed size_t uint8_t uint16_t uint32_t uint64_t unsigned void wchar_t string vector" },
    Lang { names: "csharp c# cs", line: &["//"], block: C, quotes: "\"'", long: &["\"\"\""],
        keywords: "abstract as async await base break case catch checked class const continue default delegate do else enum event explicit extern finally fixed for foreach get goto if implicit in init interface internal is lock namespace new operator out override params partial private protected public readonly record ref required return sealed set sizeof static struct switch throw try typeof unsafe using var virtual volatile when where while with yield",
        values: "true false null this bool byte char decimal double dynamic float int long object sbyte short string uint ulong ushort void" },
    Lang { names: "swift dart", line: &["//"], block: C, quotes: "\"'", long: &["\"\"\""],
        keywords: "abstract actor as associatedtype async await break case catch class const continue default defer deinit do else enum export extends extension external factory fallthrough fileprivate final for func get guard if implements import in indirect init inout internal is late lazy let library mixin mutating new on open operator override part private protocol public repeat required rethrows return sealed set some static struct super switch sync throw throws try typealias typedef unowned var weak where while with yield",
        values: "true false nil null self Self this Any Bool Character Double Float Int String Void bool double dynamic int num void List Map Set Future Stream Widget" },
    Lang { names: "zig", line: &["//"], block: None, quotes: "\"'", long: NO,
        keywords: "align allowzero and anyframe asm async await break callconv catch comptime const continue defer else enum errdefer error export extern fn for if inline noalias noinline nosuspend opaque or orelse packed pub resume return linksection struct suspend switch test threadlocal try union unreachable usingnamespace var volatile while",
        values: "true false null undefined anyerror anytype bool f16 f32 f64 i8 i16 i32 i64 i128 isize noreturn type u8 u16 u32 u64 u128 usize void" },
    Lang { names: "php", line: &["//", "#"], block: C, quotes: "\"'", long: NO,
        keywords: "abstract and as break case catch class clone const continue declare default do echo else elseif enum extends final finally fn for foreach function global goto if implements include include_once instanceof interface match namespace new or print private protected public readonly require require_once return static switch throw trait try use var while yield",
        values: "true false null TRUE FALSE NULL self parent array bool callable float int iterable mixed object string void" },
    Lang { names: "ruby rb", line: &["#"], block: None, quotes: "\"'`", long: NO,
        keywords: "alias and begin break case class def defined? do else elsif end ensure for if in module next not or raise redo require require_relative rescue retry return super then undef unless until when while yield attr_accessor attr_reader attr_writer include extend private protected public",
        values: "true false nil self __FILE__ __LINE__" },
    Lang { names: "bash sh shell zsh ksh console fish", line: &["#"], block: None, quotes: "`", long: &["\"", "'"],
        keywords: "case do done elif else esac export fi for function if in local readonly return select set shift source then time trap unset until while",
        values: "true false alias cat cd chmod chown cp curl cut echo eval exec exit find git grep head kill ln ls mkdir mv printf pwd read rm sed sleep sort ssh sudo tail tar tee test touch tr wc xargs" },
    Lang { names: "powershell pwsh ps1 posh batch bat batchfile cmd dosbatch", line: &["#", "::", "rem ", "REM "], block: Some(("<#", "#>")), quotes: "\"'", long: NO,
        keywords: "begin break call catch class continue data do else elseif end exit filter finally for foreach from function goto if in not param process return set setlocal endlocal switch throw trap try until using while echo If Else Foreach Function Param Return Try Catch ECHO SET IF FOR GOTO CALL EXIT",
        values: "$true $false $null $_ $args $env errorlevel" },
    Lang { names: "sql mysql postgresql postgres sqlite plpgsql", line: &["--"], block: C, quotes: "'\"`", long: NO,
        keywords: "add all alter analyze and any as asc begin between by cascade case check column commit constraint create cross database default delete desc distinct drop else end except exists explain foreign from full function grant group having if ilike in index inner insert intersect into is join key left like limit natural not offset on or order outer over partition primary procedure references replace returning revoke right rollback select set table then transaction trigger truncate union unique update using values view when where window with",
        values: "true false null bigint blob boolean char date decimal double float int integer json jsonb numeric real serial smallint text time timestamp timestamptz uuid varchar avg coalesce count max min now sum" },
    Lang { names: "lua luau", line: &["--"], block: Some(("--[[", "]]")), quotes: "\"'", long: NO,
        keywords: "and break do else elseif end for function goto if in local not or repeat return then until while", values: "true false nil self" },
    Lang { names: "css scss sass less", line: &["//"], block: C, quotes: "\"'", long: NO,
        keywords: "@media @import @include @mixin @use @keyframes @font-face @supports @layer @container @extend @if @else @each @for @function @return @tailwind @apply !important",
        values: "auto none inherit initial unset block flex grid inline absolute relative fixed sticky solid transparent" },
    Lang { names: "json jsonc json5", line: &["//"], block: C, quotes: "\"'", long: NO, keywords: "", values: "true false null" },
    Lang { names: "yaml yml toml ini cfg conf dosini properties env dotenv", line: &["#", ";"], block: None, quotes: "\"'", long: &["\"\"\"", "'''"],
        keywords: "", values: "true false null yes no on off" },
    Lang { names: "docker dockerfile containerfile", line: &["#"], block: None, quotes: "\"'", long: NO,
        keywords: "ADD ARG AS CMD COPY ENTRYPOINT ENV EXPOSE FROM HEALTHCHECK LABEL ONBUILD RUN SHELL STOPSIGNAL USER VOLUME WORKDIR", values: "" },
    Lang { names: "make makefile mf bsdmake", line: &["#"], block: None, quotes: "\"'", long: NO,
        keywords: "define endef else endif export ifdef ifeq ifndef ifneq include override unexport vpath .PHONY", values: "" },
    Lang { names: "nginx hcl terraform tf graphql gql graphqls", line: &["#", "//"], block: C, quotes: "\"'", long: &["\"\"\""],
        keywords: "http server location upstream events listen server_name root index proxy_pass proxy_set_header return rewrite include if set ssl_certificate ssl_certificate_key try_files resource variable output module provider data locals terraform for in type query mutation subscription fragment on input enum interface union scalar schema directive implements extend",
        values: "true false null on off Int Float String Boolean ID string number bool list map any" },
];

/// Splits src, in the language a fence names, into coloured pieces; None when
/// it is not one nr knows.
pub fn pieces<'a>(lang: &str, src: &'a str) -> Option<Vec<(Class, &'a str)>> {
    let lang = lang.to_lowercase();
    match lang.as_str() {
        "" => None,
        "diff" | "udiff" | "patch" => Some(src.split_inclusive('\n').map(|l| (diff_line(l), l)).collect()),
        "html" | "xml" | "svg" | "vue" | "svelte" | "xhtml" => Some(markup(src)),
        "markdown" | "md" => Some(
            src.split_inclusive('\n')
                .map(|l| (if l.starts_with('#') { Value } else if l.starts_with('>') { Comment } else { Plain }, l))
                .collect(),
        ),
        _ => LANGS.iter().find(|l| l.names.split(' ').any(|n| n == lang)).map(|l| lex(l, &lang, src)),
    }
}

fn diff_line(l: &str) -> Class {
    match l.as_bytes().first() {
        _ if l.starts_with("+++") || l.starts_with("---") || l.starts_with("diff ") || l.starts_with("index ") => Comment,
        Some(b'+') => Added,
        Some(b'-') => Removed,
        Some(b'@') => Value,
        _ => Plain,
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Where a string that starts here ends: after q, or at the line's end.
fn string_end(s: &str, q: &str, long: bool) -> usize {
    let mut esc = false;
    for (i, c) in s.char_indices().skip_while(|(i, _)| *i < q.len()) {
        if esc {
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if s[i..].starts_with(q) {
            return i + q.len();
        } else if c == '\n' && !long {
            return i;
        }
    }
    s.len()
}

fn lex<'a>(l: &Lang, name: &str, src: &'a str) -> Vec<(Class, &'a str)> {
    let listed = |list: &str, w: &str| list.split(' ').any(|k| !k.is_empty() && k == w);
    let any_case = l.names.starts_with("sql");
    let keyed = l.names.starts_with("json") || l.names.starts_with("yaml"); // name: value, name = value
    let css = l.names.starts_with("css");
    let mut out: Vec<(Class, &str)> = vec![];
    let (mut i, mut before) = (0, '\n');
    while let Some(c) = src[i..].chars().next() {
        let s = &src[i..];
        // What ends a name here: a colon, or an equals sign in a config.
        let names = |n: usize| {
            let after = s[n..].trim_start_matches([' ', '\t']);
            after.starts_with(':') && !after.starts_with("::") || keyed && after.starts_with('=')
        };
        let comment = |p: &&&str| s.starts_with(**p) && (!matches!(**p, "#" | ";") || before.is_whitespace()) && !(css && before == ':');
        let block = l.block.filter(|b| s.starts_with(b.0));
        let (class, n) = if let Some((a, z)) = block {
            (Comment, s[a.len()..].find(z).map_or(s.len(), |e| a.len() + e + z.len()))
        } else if name != "css" && l.line.iter().any(|p| comment(&p)) {
            (Comment, s.find('\n').unwrap_or(s.len()))
        } else if let Some(q) = l.long.iter().find(|q| s.starts_with(**q)) {
            (Text, string_end(s, q, true))
        } else if l.quotes.contains(c) {
            let n = string_end(s, &s[..c.len_utf8()], false);
            (if keyed && names(n) { Name } else { Text }, n)
        } else if c.is_ascii_digit() && !is_word(before) {
            (Text, s.find(|c| !is_word(c) && c != '.' && c != '%').unwrap_or(s.len()))
        } else if is_word(c) || matches!(c, '@' | '#' | '$' | '!' | '.') && s[1..].starts_with(char::is_alphabetic) {
            let dash = css || keyed;
            let from = c.len_utf8();
            let n = s[from..].find(|c| !(is_word(c) || c == '?' || (dash && matches!(c, '-' | '.')))).map_or(s.len(), |e| from + e);
            // The ? is only part of a word in Ruby's defined?.
            let n = if s[..n].ends_with('?') && !listed(l.keywords, &s[..n]) { n - 1 } else { n };
            let w = &s[..n];
            let lower = w.to_lowercase();
            let w = if any_case { lower.as_str() } else { w };
            let class = if before == '.' && !css && !keyed {
                if s[n..].starts_with('(') { Call } else { Plain }
            } else if (keyed || css) && names(n) {
                Name
            } else if listed(l.keywords, w) {
                Keyword
            } else if listed(l.values, w) {
                Value
            } else if s[n..].starts_with('(') || s[n..].starts_with("!(") {
                Call
            } else {
                Plain
            };
            (class, n)
        } else {
            (Plain, c.len_utf8())
        };
        let n = n.max(c.len_utf8());
        before = src[..i + n].chars().next_back().unwrap_or(' ');
        match out.last_mut() {
            Some((p, t)) if *p == class && class == Plain => *t = &src[i - t.len()..i + n],
            _ => out.push((class, &src[i..i + n])),
        }
        i += n;
    }
    out
}

/// HTML and XML: tags, their attributes and values, comments.
fn markup(src: &str) -> Vec<(Class, &str)> {
    let (mut out, mut i, mut tag) = (vec![], 0, false);
    while let Some(c) = src[i..].chars().next() {
        let s = &src[i..];
        let (class, n) = if s.starts_with("<!--") {
            (Comment, s.find("-->").map_or(s.len(), |e| e + 3))
        } else if !tag && c == '<' && s[1..].starts_with(|c: char| c.is_alphabetic() || matches!(c, '/' | '!' | '?')) {
            tag = true;
            let end = s.char_indices().skip(2).find(|(_, c)| c.is_whitespace() || matches!(c, '>' | '/'));
            (Name, end.map_or(s.len(), |(i, _)| i))
        } else if tag && (c == '>' || s.starts_with("/>")) {
            tag = false;
            (Name, if c == '>' { 1 } else { 2 })
        } else if tag && matches!(c, '"' | '\'') {
            (Text, s[1..].find(c).map_or(s.len(), |e| e + 2))
        } else if tag && (is_word(c) || c == ':' || c == '@') {
            (Value, s.find(|c: char| c.is_whitespace() || matches!(c, '=' | '>' | '/')).unwrap_or(s.len()).max(c.len_utf8()))
        } else if tag {
            (Plain, c.len_utf8())
        } else {
            (Plain, s[c.len_utf8()..].find('<').map_or(s.len(), |e| c.len_utf8() + e))
        };
        out.push((class, &src[i..i + n]));
        i += n;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has(lang: &str, src: &str, want: &[(Class, &str)]) {
        let p = pieces(lang, src).unwrap();
        assert_eq!(p.iter().map(|p| p.1).collect::<String>(), src, "nothing lost");
        for w in want {
            assert!(p.contains(w), "{lang}: {w:?} not in {p:?}");
        }
    }

    #[test]
    fn languages() {
        has("go", "func main() { x := \"a\\\"b\" // hi\n}", &[(Keyword, "func"), (Call, "main"), (Text, "\"a\\\"b\""), (Comment, "// hi")]);
        has("rs", "let v: Vec<u8> = vec![1]; it's", &[(Keyword, "let"), (Value, "u8"), (Text, "1")]);
        has("python", "def f(self):\n  \"\"\"a\nb\"\"\"\n  return None # x", &[(Text, "\"\"\"a\nb\"\"\""), (Value, "None"), (Comment, "# x")]);
        has("bash", "echo $# \"a # b\" # c", &[(Text, "\"a # b\""), (Comment, "# c")]);
        has("json", "{\"a\": \"b\", \"n\": -1.5}", &[(Name, "\"a\""), (Text, "\"b\""), (Text, "1.5")]);
        has("yaml", "a-b: true # c\nurl: http://x", &[(Name, "a-b"), (Value, "true"), (Comment, "# c")]);
        has("SQL", "SELECT count(*) FROM t", &[(Keyword, "SELECT"), (Value, "count")]);
        has("css", "a { color: red; /* x */ background: url(http://y) }", &[(Name, "color"), (Comment, "/* x */")]);
        has("html", "<a href=\"x\">hi</a><!-- c -->", &[(Name, "<a"), (Value, "href"), (Text, "\"x\""), (Plain, "hi"), (Comment, "<!-- c -->")]);
        has("diff", "@@ 1\n-a\n+b\n", &[(Removed, "-a\n"), (Added, "+b\n")]);
        assert!(pieces("brainfuck", "+").is_none() && pieces("", "x").is_none());
    }

    #[test]
    fn no_input_breaks_it() {
        let odd = "é\"'`<é></<!é<!--/*#$@!.é\\";
        for l in LANGS.iter().map(|l| l.names.split(' ').next().unwrap()).chain(["html", "diff", "md"]) {
            for (i, _) in odd.char_indices() {
                has(l, &odd[i..], &[]);
                has(l, &odd[..i], &[]);
            }
        }
    }
}
