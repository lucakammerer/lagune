use alloc::{boxed::Box, collections::BTreeSet, format, string::String, sync::Arc, vec, vec::Vec};
use core::{iter, ops::RangeInclusive};

/// Whether nothing with this `name` is ever synced, because a disk may open `.git` by it. Some do not
/// tell `.GIT` from it, or do without invisible signs and what is at the end. `git~1` is its short name
/// on Windows. Git accepts none of these names in a project either, except for a few of the signs.
pub(crate) fn is_git_folder(name: &str) -> bool {
    is_called(name, ".git") || is_called(name, "git~1")
}

/// Whether some disk may open what is called `name` as `other`.
pub(crate) fn is_called(name: &str, other: &str) -> bool {
    let mut rest = name.chars().filter(|&sign| !is_invisible(sign));
    let is_next = |sign: char| rest.next().is_some_and(|it| folded(it) == folded(sign));
    let starts_like_it = other.chars().all(is_next);
    let end = rest.find(|sign| !['.', ' '].contains(sign));
    // On Windows, a colon ends the name of a file, and a backslash that of a folder.
    starts_like_it && end.is_none_or(|sign| [':', '\\'].contains(&sign))
}

/// Without the difference between capital and small letters, as a disk may compare names. For Unicode, two
/// more signs are the same as an ASCII letter.
fn folded(sign: char) -> char {
    match sign {
        '\u{17f}' => 's',
        '\u{212a}' => 'k',
        _ => sign.to_ascii_lowercase(),
    }
}

fn is_invisible(sign: char) -> bool {
    !sign.is_ascii() && INVISIBLE.iter().any(|signs| signs.contains(&sign))
}

/// What Unicode calls `Default_Ignorable_Code_Point`.
const INVISIBLE: [RangeInclusive<char>; 17] = [
    '\u{ad}'..='\u{ad}',
    '\u{34f}'..='\u{34f}',
    '\u{61c}'..='\u{61c}',
    '\u{115f}'..='\u{1160}',
    '\u{17b4}'..='\u{17b5}',
    '\u{180b}'..='\u{180f}',
    '\u{200b}'..='\u{200f}',
    '\u{202a}'..='\u{202e}',
    '\u{2060}'..='\u{206f}',
    '\u{3164}'..='\u{3164}',
    '\u{fe00}'..='\u{fe0f}',
    '\u{feff}'..='\u{feff}',
    '\u{ffa0}'..='\u{ffa0}',
    '\u{fff0}'..='\u{fff8}',
    '\u{1bca0}'..='\u{1bca3}',
    '\u{1d173}'..='\u{1d17a}',
    '\u{e0000}'..='\u{e0fff}',
];

/// The files with rules. When one of them changes on the disk, a new scan is needed. `.cloudignore` is an
/// earlier name of `.laguneignore` and still counts.
pub const RULE_FILES: [&str; 3] = [".gitignore", ".cloudignore", ".laguneignore"];

/// What decides in one folder about everything in it and below.
#[derive(Default)]
pub struct IgnoreFiles<'a> {
    /// The bytes of its `.gitignore`, its `.cloudignore` and its `.laguneignore`, empty if there is none.
    pub gitignore: &'a [u8],
    pub cloudignore: &'a [u8],
    pub laguneignore: &'a [u8],
    /// What the repository tracks that starts here, if the folder has a `.git`.
    pub repository: Option<Tracked>,
}

/// Says what in one folder is not synced.
///
/// `.gitignore` works as in Git: what is tracked is never ignored, and nothing in an ignored folder
/// can be brought back. It also counts outside of repositories, because other devices do not get the
/// `.git` folder. `.laguneignore` has the same syntax and decides before `.gitignore` and Git do. So does
/// `.cloudignore`, and if one folder has both, they count as one file that ends with `.laguneignore`.
#[derive(Clone)]
pub struct Rules(Arc<Folder>);

struct Folder {
    above: Option<Rules>,
    /// From the synced folder, with a slash at the end. Empty for the synced folder itself.
    path: String,
    ignored_by: Option<Source>,
    gitignore: Vec<Pattern>,
    /// From `.cloudignore` and then `.laguneignore`.
    own: Vec<Pattern>,
    repository: Option<Tracked>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Git,
    Own,
}

/// How many rules match something that none leaves out in the end, or a folder above it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counts {
    pub(crate) against: u32,
    /// Those with `!`, and one more if Git tracks it.
    pub(crate) in_favour: u32,
}

/// The same for a file and for a folder with that name, because some rules only match folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Said {
    pub(crate) file: Counts,
    pub(crate) folder: Counts,
}

impl Said {
    /// Whether that has changed in favour of what is there now since `old`. A rule about something else
    /// changes nothing.
    pub(crate) fn allows_more(self, old: Self, is_folder: bool) -> bool {
        let [now, old] = [self, old].map(|said| if is_folder { said.folder } else { said.file });
        now.against < old.against || now.in_favour > old.in_favour
    }
}

impl Rules {
    /// The rules for what is in the synced folder itself.
    pub fn new(files: IgnoreFiles) -> Self {
        Self::folder(None, String::new(), None, files)
    }

    /// The rules for what is in the folder `name` of this one.
    pub fn enter(&self, name: &str, files: IgnoreFiles) -> Self {
        let path = format!("{}{name}/", self.0.path);
        let ignored_by = self.ignored_by(name, true).filter(|&source| {
            // Git does not look beyond the repository.
            source == Source::Own || files.repository.is_none()
        });
        Self::folder(Some(self.clone()), path, ignored_by, files)
    }

    fn folder(
        above: Option<Self>,
        path: String,
        ignored_by: Option<Source>,
        files: IgnoreFiles,
    ) -> Self {
        let mut own = parse(files.cloudignore);
        own.extend(parse(files.laguneignore));
        Self(Arc::new(Folder {
            above,
            path,
            ignored_by,
            gitignore: parse(files.gitignore),
            own,
            repository: files.repository,
        }))
    }

    /// Whether `name` in this folder is not synced. If it is a folder, neither is anything in it.
    pub fn is_ignored(&self, name: &str, is_folder: bool) -> bool {
        match self.ignored_by(name, is_folder) {
            None => false,
            Some(Source::Own) => true,
            Some(Source::Git) => !self.is_tracked(name, is_folder),
        }
    }

    /// What the rules say about `name` in this folder. `None` if they leave it out.
    pub fn said(&self, name: &str, is_folder: bool) -> Option<Said> {
        let said = || Said {
            file: self.counts(name, false),
            folder: self.counts(name, true),
        };
        (!self.is_ignored(name, is_folder)).then(said)
    }

    fn counts(&self, name: &str, is_folder: bool) -> Counts {
        let mut said = Counts {
            against: 0,
            in_favour: u32::from(self.is_tracked(name, is_folder)),
        };
        let path = format!("{}{name}", self.0.path);
        for folder in self.folders() {
            let path = &path[folder.path.len()..];
            let slashes = path.match_indices('/');
            let above = slashes.map(|(slash, _)| (&path[..slash], true));
            for (path, is_folder) in above.chain([(path, is_folder)]) {
                let patterns = folder.gitignore.iter().chain(&folder.own);
                for pattern in patterns.filter(|it| it.matches(path.as_bytes(), is_folder)) {
                    match pattern.is_negated {
                        true => said.in_favour += 1,
                        false => said.against += 1,
                    }
                }
            }
        }
        said
    }

    fn ignored_by(&self, name: &str, is_folder: bool) -> Option<Source> {
        if is_git_folder(name) {
            return Some(Source::Own);
        }
        let above = self.0.ignored_by;
        if above == Some(Source::Own) {
            return above;
        }
        let path = format!("{}{name}", self.0.path);
        let decide = |patterns: &[Pattern], folder: &Folder| {
            let path = &path.as_bytes()[folder.path.len()..];
            // The last one counts.
            let mut from_last = patterns.iter().rev();
            let pattern = from_last.find(|pattern| pattern.matches(path, is_folder))?;
            Some(!pattern.is_negated)
        };
        let mut folders = self.folders();
        let by_own = folders.find_map(|folder| decide(&folder.own, folder));
        if by_own == Some(true) {
            return Some(Source::Own);
        }
        if above.is_some() || by_own.is_some() {
            return above;
        }
        for folder in self.folders() {
            if let Some(is_ignored) = decide(&folder.gitignore, folder) {
                return is_ignored.then_some(Source::Git);
            }
            if folder.repository.is_some() {
                break;
            }
        }
        None
    }

    fn is_tracked(&self, name: &str, is_folder: bool) -> bool {
        let repositories = self
            .folders()
            .filter_map(|folder| Some((folder, folder.repository.as_ref()?)));
        // An outer repository can still track what was there before the inner one.
        repositories
            .enumerate()
            .any(|(outside, (folder, Tracked(paths)))| {
                let path = format!("{}{name}", &self.0.path[folder.path.len()..]);
                let within = format!("{path}/").into_bytes();
                let mut from_first = paths.range(within.clone()..);
                let mut folders = path.match_indices('/').map(|(slash, _)| &path[..=slash]);
                paths.contains(path.as_bytes())
                    || outside == 0 && folders.any(|folder| paths.contains(folder.as_bytes()))
                    || is_folder && from_first.next().is_some_and(|it| it.starts_with(&within))
            })
    }

    /// This folder and the ones above it.
    fn folders(&self) -> impl Iterator<Item = &Folder> {
        iter::successors(Some(&*self.0), |folder| Some(&*folder.above.as_ref()?.0))
    }
}

/// The paths that a Git repository tracks, whether a rule matches them or not. One with a slash at
/// the end is a folder that a sparse checkout leaves out. Nobody knows what is tracked in it, so
/// everything counts.
#[derive(Clone, Debug, Default)]
pub struct Tracked(BTreeSet<Vec<u8>>);

impl Tracked {
    /// Reads the file `index` of a repository. The default is right if there is none yet.
    ///
    /// `None` if it is damaged, unknown, split into two files, or made to need a lot of memory. Then
    /// nobody knows which ignored files belong to the project, so the caller must not guess.
    pub fn parse(index: &[u8]) -> Option<Self> {
        // The index does not say whether its hashes are SHA-1 or SHA-256, but only one of them fits.
        [20, 32]
            .into_iter()
            .find_map(|hash_len| parse_index(index, hash_len))
    }
}

/// See `gitformat-index(5)`.
fn parse_index(index: &[u8], hash_len: usize) -> Option<Tracked> {
    const EXTENDED: u16 = 0x4000;
    const LEN: u16 = 0x0fff;
    let end = index.len().checked_sub(hash_len)?;
    let mut rest = index[..end].strip_prefix(b"DIRC")?;
    let version = number(&mut rest)?;
    if !(2..=4).contains(&version) {
        return None;
    }
    let count = number(&mut rest)?;
    let mut paths = BTreeSet::new();
    let mut path = Vec::new();
    let mut kept_in_all = 0;
    for _ in 0..count {
        let before = rest.len();
        // Times, owner, size and hash.
        rest.split_off(..40 + hash_len)?;
        let flags = u16::from_be_bytes(*rest.split_off(..2)?.as_array()?);
        if flags & EXTENDED != 0 {
            rest.split_off(..2)?;
        }
        if version == 4 {
            // It starts like the one before, without that many bytes at the end.
            let kept = path.len().checked_sub(offset(&mut rest)?)?;
            path.truncate(kept);
            // Every path is in memory as a whole, so a small file could need any amount of it. An
            // entry has more than 60 bytes, so even real paths with 900 bytes each stay below this.
            kept_in_all += kept;
            if kept_in_all > 16 * index.len() {
                return None;
            }
        } else {
            path.clear();
        }
        let len = rest.iter().position(|&byte| byte == 0)?;
        path.extend_from_slice(rest.split_off(..len)?);
        let padding = match version {
            4 => 1,
            _ => 8 - (before - rest.len()) % 8,
        };
        let padding = rest.split_off(..padding)?;
        let is_right = usize::from(flags & LEN) == path.len().min(LEN.into());
        if !is_right || path.is_empty() || padding.iter().any(|&byte| byte != 0) {
            return None;
        }
        paths.insert(path.clone());
    }
    while !rest.is_empty() {
        let name = rest.split_off(..4)?;
        let len = number(&mut rest)?;
        rest.split_off(..usize::try_from(len).ok()?)?;
        // Only an extension with a small first letter changes what the entries mean. `sdir` allows
        // whole folders as entries.
        if name[0].is_ascii_lowercase() && name != b"sdir" {
            return None;
        }
    }
    Some(Tracked(paths))
}

fn number(rest: &mut &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(*rest.split_off(..4)?.as_array()?))
}

/// Seven bits per byte, as in the offsets of pack files.
fn offset(rest: &mut &[u8]) -> Option<usize> {
    let mut byte = *rest.split_off_first()?;
    let mut value = usize::from(byte & 0x7f);
    while byte & 0x80 != 0 {
        byte = *rest.split_off_first()?;
        value = value.checked_add(1)?.checked_mul(128)? | usize::from(byte & 0x7f);
    }
    Some(value)
}

/// A line of a file with rules.
struct Pattern {
    is_negated: bool,
    only_folders: bool,
    /// Matches a name anywhere below, not a path from the folder with the rules.
    any_folder: bool,
    /// The parts without wildcards at both ends. Most paths are ruled out by them alone.
    start: Vec<u8>,
    middle: Vec<Token>,
    end: Vec<u8>,
}

enum Token {
    Byte(u8),
    /// `?`, or one of the bytes in brackets.
    Any,
    OneOf(Box<[bool; 256]>),
    /// `*`
    Star,
    /// `**` before a slash or at the end.
    Everything,
    /// `**/`, which can also stand for nothing.
    Folders,
}

fn parse(file: &[u8]) -> Vec<Pattern> {
    let file = file.strip_prefix("\u{feff}".as_bytes()).unwrap_or(file);
    let lines = file.split(|&byte| byte == b'\n');
    lines.filter_map(Pattern::parse).collect()
}

impl Pattern {
    /// `None` if the line matches nothing. Git does not report wrong lines either.
    fn parse(line: &[u8]) -> Option<Self> {
        if line.starts_with(b"#") {
            return None;
        }
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let line = line.split(|&byte| byte == 0).next()?;
        let line = without_spaces_at_end(line);
        let (is_negated, line) = match line.strip_prefix(b"!") {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let (only_folders, line) = match line.strip_suffix(b"/") {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        if line.is_empty() {
            return None;
        }
        let any_folder = !line.contains(&b'/');
        let line = line.strip_prefix(b"/").unwrap_or(line);
        let is_wildcard = |byte| b"*?[\\".contains(byte);
        let start_len = line.iter().position(is_wildcard).unwrap_or(line.len());
        let (start, rest) = line.split_at(start_len);
        // Before 2.52, Git took `**` in `a**/b` for folders too, against its manual. The version that
        // ignores more counts.
        let at_start = !is_negated || start.is_empty() || start.ends_with(b"/");
        let mut middle = tokens(rest, at_start)?;
        let mut end = Vec::new();
        while let Some(Token::Byte(byte)) = middle.last() {
            end.push(*byte);
            middle.pop();
        }
        end.reverse();
        Some(Self {
            is_negated,
            only_folders,
            any_folder,
            start: start.into(),
            middle,
            end,
        })
    }

    fn matches(&self, path: &[u8], is_folder: bool) -> bool {
        if self.only_folders && !is_folder {
            return false;
        }
        let text = if self.any_folder {
            path.rsplit(|&byte| byte == b'/').next().unwrap_or(path)
        } else {
            path
        };
        let text = text.strip_prefix(&*self.start);
        text.and_then(|text| text.strip_suffix(&*self.end))
            .is_some_and(|text| matches(&self.middle, text))
    }
}

/// Spaces at the end do not count, except after a backslash.
fn without_spaces_at_end(line: &[u8]) -> &[u8] {
    let mut len = 0;
    let mut bytes = line.iter().enumerate();
    while let Some((index, &byte)) = bytes.next() {
        match byte {
            b' ' => {}
            b'\\' => len = bytes.next().map_or(index, |(next, _)| next) + 1,
            _ => len = index + 1,
        }
    }
    &line[..len]
}

/// `None` if a bracket or the escape at the end is not complete. `at_start` is whether this is the
/// start or after a slash, where `**` has its meaning.
fn tokens(pattern: &[u8], mut at_start: bool) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut rest = pattern;
    while let Some(&byte) = rest.split_off_first() {
        let token = match byte {
            b'\\' => Token::Byte(*rest.split_off_first()?),
            b'?' => Token::Any,
            b'[' => Token::OneOf(Box::new(brackets(&mut rest)?)),
            b'*' => {
                let stars = rest.iter().take_while(|&&byte| byte == b'*').count();
                rest = &rest[stars..];
                if stars == 0 || !at_start {
                    Token::Star
                } else if let Some(after) = rest.strip_prefix(b"/") {
                    rest = after;
                    Token::Folders
                } else if rest.is_empty() || rest.starts_with(b"\\/") {
                    Token::Everything
                } else {
                    Token::Star
                }
            }
            _ => Token::Byte(byte),
        };
        at_start = matches!(token, Token::Byte(b'/') | Token::Folders);
        tokens.push(token);
    }
    Some(tokens)
}

/// The bytes that the brackets match, which are open already. Never a slash.
fn brackets(rest: &mut &[u8]) -> Option<[bool; 256]> {
    let mut set = [false; 256];
    let is_negated = matches!(rest.first(), Some(b'!' | b'^'));
    if is_negated {
        rest.split_off_first();
    }
    // Where a range could start.
    let mut before = None;
    let mut is_first = true;
    loop {
        let mut byte = *rest.split_off_first()?;
        if byte == b']' && !is_first {
            break;
        }
        is_first = false;
        if byte == b'-'
            && let Some(from) = before.take()
            && rest.first().is_some_and(|&next| next != b']')
        {
            let mut to = *rest.split_off_first()?;
            if to == b'\\' {
                to = *rest.split_off_first()?;
            }
            (from..=to).for_each(|byte| set[usize::from(byte)] = true);
            continue;
        }
        if byte == b'[' && rest.starts_with(b":") {
            let len = rest.iter().position(|&byte| byte == b']')?;
            if let Some(name) = rest[1..len].strip_suffix(b":") {
                let is_in_class = class(name)?;
                (0..=u8::MAX)
                    .filter(is_in_class)
                    .for_each(|byte| set[usize::from(byte)] = true);
                *rest = &rest[len + 1..];
                before = None;
                continue;
            }
        }
        if byte == b'\\' {
            byte = *rest.split_off_first()?;
        }
        set[usize::from(byte)] = true;
        before = Some(byte);
    }
    if is_negated {
        set = set.map(|is_in| !is_in);
    }
    set[usize::from(b'/')] = false;
    Some(set)
}

fn class(name: &[u8]) -> Option<fn(&u8) -> bool> {
    Some(match name {
        b"alnum" => u8::is_ascii_alphanumeric,
        b"alpha" => u8::is_ascii_alphabetic,
        b"blank" => |byte| b" \t".contains(byte),
        b"cntrl" => u8::is_ascii_control,
        b"digit" => u8::is_ascii_digit,
        b"graph" => u8::is_ascii_graphic,
        b"lower" => u8::is_ascii_lowercase,
        b"print" => |byte| (b' '..=b'~').contains(byte),
        b"punct" => u8::is_ascii_punctuation,
        b"space" => |byte| b" \t\n\r".contains(byte),
        b"upper" => u8::is_ascii_uppercase,
        b"xdigit" => u8::is_ascii_hexdigit,
        _ => return None,
    })
}

/// Follows all ways to match at once. Trying one after the other could take forever.
fn matches(tokens: &[Token], text: &[u8]) -> bool {
    // Whether the tokens so far can match the text up to each position.
    let mut reached = vec![false; text.len() + 1];
    reached[0] = true;
    for token in tokens {
        // For wildcards of any length: whether a position before this one was reached.
        let mut is_open = false;
        let mut previous = false;
        for (index, now) in reached.iter_mut().enumerate() {
            let byte = index.checked_sub(1).map(|index| text[index]);
            let was_reached = *now;
            *now = match token {
                Token::Byte(expected) => previous && byte == Some(*expected),
                Token::Any => previous && byte != Some(b'/'),
                Token::OneOf(set) => previous && byte.is_some_and(|byte| set[usize::from(byte)]),
                Token::Star => {
                    is_open = was_reached || is_open && byte != Some(b'/');
                    is_open
                }
                Token::Everything => {
                    is_open |= was_reached;
                    is_open
                }
                Token::Folders => {
                    let is_after_folder = is_open && byte == Some(b'/');
                    is_open |= was_reached;
                    was_reached || is_after_folder
                }
            };
            previous = was_reached;
        }
    }
    reached.last() == Some(&true)
}
