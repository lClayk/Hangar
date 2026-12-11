//! A game repo's instruction files: the markdown at its root that agents read by themselves
//! whenever they work in it, AGENTS.md for most agents and CLAUDE.md for Claude Code. The Skills
//! page lists them and edits them in place.

use std::path::{Path, PathBuf};
use std::{fs, io};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Instructions {
    Agents,
    Claude,
}

impl Instructions {
    pub const ALL: [Instructions; 2] = [Instructions::Agents, Instructions::Claude];

    pub fn file(self) -> &'static str {
        match self {
            Instructions::Agents => "AGENTS.md",
            Instructions::Claude => "CLAUDE.md",
        }
    }

    /// Who reads it, as the Skills page says it.
    pub fn readers(self) -> &'static str {
        match self {
            Instructions::Agents => "Most agents read it whenever they work in this repo",
            Instructions::Claude => "Claude Code reads it whenever it works in this repo",
        }
    }

    pub fn path(self, folder: &Path) -> PathBuf {
        folder.join(self.file())
    }
}

/// An instruction file the Skills page lists.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Listed {
    pub file: Instructions,
    /// Its size in bytes; None until it is written.
    pub size: Option<u64>,
}

/// The instruction files in `folder`, AGENTS.md first. A CLAUDE.md linked to AGENTS.md is that
/// file, so it is listed once. With neither there, AGENTS.md, which the first edit writes.
pub fn listed(folder: &Path) -> Vec<Listed> {
    let size = |file: Instructions| fs::metadata(file.path(folder)).ok().filter(|m| m.is_file()).map(|m| m.len());
    let real = |file: Instructions| fs::canonicalize(file.path(folder)).ok();
    let agents = real(Instructions::Agents);
    let linked = agents.is_some() && agents == real(Instructions::Claude);
    let mut listed: Vec<Listed> = Instructions::ALL
        .into_iter()
        .filter(|file| !(linked && *file == Instructions::Claude))
        .filter_map(|file| Some(Listed { file, size: Some(size(file)?) }))
        .collect();
    if listed.is_empty() {
        listed.push(Listed { file: Instructions::Agents, size: None });
    }
    listed
}

/// An instruction file's text with `\n` line ends, and whether the file uses `\r\n`, which
/// `write` keeps. A file not written yet is empty.
pub fn read(path: &Path) -> io::Result<(String, bool)> {
    match fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            Ok((text.replace("\r\n", "\n"), text.contains("\r\n")))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((String::new(), false)),
        Err(error) => Err(error),
    }
}

/// Writes `text` to the instruction file at `path`, with `\r\n` line ends when `crlf`. A file
/// not written yet stays unwritten while `text` is blank, so opening one leaves nothing behind.
/// Writes through a link, so a linked CLAUDE.md stays linked.
pub fn write(path: &Path, text: &str, crlf: bool) -> io::Result<()> {
    if text.trim().is_empty() && !path.exists() {
        return Ok(());
    }
    match crlf {
        true => fs::write(path, text.replace("\r\n", "\n").replace('\n', "\r\n")),
        false => fs::write(path, text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_the_files_there_or_agents_md_to_write() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        assert_eq!(listed(folder), vec![Listed { file: Instructions::Agents, size: None }]);

        let claude = Instructions::Claude.path(folder);
        write(&claude, "Use tabs.\n", false).unwrap();
        assert_eq!(listed(folder), vec![Listed { file: Instructions::Claude, size: Some(10) }]);

        write(&Instructions::Agents.path(folder), "", false).unwrap();
        assert!(!Instructions::Agents.path(folder).exists(), "blank never writes a new file");
        write(&Instructions::Agents.path(folder), "x", false).unwrap();
        let files: Vec<_> = listed(folder).into_iter().map(|l| l.file).collect();
        assert_eq!(files, Instructions::ALL);
    }

    #[test]
    fn keeps_the_files_line_ends() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("AGENTS.md");
        fs::write(&path, "# Game\r\n\r\nUse tabs.\r\n").unwrap();
        let (text, crlf) = read(&path).unwrap();
        assert_eq!((text.as_str(), crlf), ("# Game\n\nUse tabs.\n", true));
        write(&path, &format!("{text}Test first.\n"), crlf).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "# Game\r\n\r\nUse tabs.\r\nTest first.\r\n");
    }
}
