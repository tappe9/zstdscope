#![forbid(unsafe_code)]

mod json;
mod render;

use std::{
    fmt, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use zstdscope::{InspectionLimits, ResourceLimitKind, ZstdError, ZstdFile};

const DEFAULT_MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;
const DEFAULT_MAX_FRAMES: usize = 16_384;
const DEFAULT_MAX_BLOCKS_PER_FRAME: usize = 65_536;
const DEFAULT_MAX_TOTAL_BLOCKS: usize = 262_144;

#[derive(Debug, Parser)]
#[command(
    name = "zstdscope",
    version,
    about = "Inspect Zstandard compressed data"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect the structural metadata of a Zstandard file.
    Inspect {
        file: PathBuf,
        /// Emit machine-readable JSON instead of the human-readable summary.
        #[arg(long)]
        json: bool,
        /// Maximum encoded input size to read into memory.
        #[arg(
            long,
            default_value_t = DEFAULT_MAX_INPUT_BYTES,
            value_name = "BYTES"
        )]
        max_input_bytes: u64,
        /// Maximum number of top-level frames (Standard and Skippable).
        #[arg(long, default_value_t = DEFAULT_MAX_FRAMES, value_name = "COUNT", value_parser = parse_positive_limit)]
        max_frames: usize,
        /// Maximum number of blocks in any one Standard Frame.
        #[arg(long, default_value_t = DEFAULT_MAX_BLOCKS_PER_FRAME, value_name = "COUNT", value_parser = parse_positive_limit)]
        max_blocks_per_frame: usize,
        /// Maximum number of blocks across all Standard Frames.
        #[arg(long, default_value_t = DEFAULT_MAX_TOTAL_BLOCKS, value_name = "COUNT", value_parser = parse_positive_limit)]
        max_total_blocks: usize,
    },
}

fn parse_positive_limit(value: &str) -> Result<usize, String> {
    value
        .parse::<std::num::NonZeroUsize>()
        .map(std::num::NonZeroUsize::get)
        .map_err(|_| "expected a positive count representable on this platform".to_owned())
}

fn main() -> ExitCode {
    let stdout = io::stdout();
    let mut stdout = stdout.lock();

    match run(Cli::parse(), &mut stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.is_broken_pipe() => ExitCode::SUCCESS,
        Err(error) => {
            let stderr = io::stderr();
            let mut stderr = stderr.lock();
            let _ = writeln!(stderr, "{error}");
            ExitCode::FAILURE
        }
    }
}

fn run<W: Write>(cli: Cli, writer: &mut W) -> Result<(), CliError> {
    match cli.command {
        Command::Inspect {
            file,
            json,
            max_input_bytes,
            max_frames,
            max_blocks_per_frame,
            max_total_blocks,
        } => inspect_file(
            file,
            json,
            max_input_bytes,
            InspectionLimits {
                max_frames,
                max_blocks_per_frame,
                max_total_blocks,
            },
            writer,
        ),
    }
}

fn inspect_file<W: Write>(
    path: PathBuf,
    json: bool,
    max_input_bytes: u64,
    limits: InspectionLimits,
    writer: &mut W,
) -> Result<(), CliError> {
    let input = read_input_with_limit(&path, max_input_bytes)?;
    let file = zstdscope::inspect_with_limits(&input, limits).map_err(CliError::Parse)?;
    write_inspection(writer, &file, json)
}

fn read_input_with_limit(path: &Path, max_input_bytes: u64) -> Result<Vec<u8>, CliError> {
    let file = fs::File::open(path).map_err(|source| CliError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    let metadata = file.metadata().map_err(|source| CliError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if metadata.len() > max_input_bytes {
        return Err(CliError::InputTooLarge {
            path: path.to_path_buf(),
            limit: max_input_bytes,
            observed: metadata.len(),
        });
    }

    let probe_limit = max_input_bytes.saturating_add(1);
    let mut input = Vec::new();
    file.take(probe_limit)
        .read_to_end(&mut input)
        .map_err(|source| CliError::Io {
            path: path.to_path_buf(),
            source,
        })?;

    let observed = input.len() as u64;
    if observed > max_input_bytes {
        return Err(CliError::InputTooLarge {
            path: path.to_path_buf(),
            limit: max_input_bytes,
            observed,
        });
    }

    Ok(input)
}

fn write_inspection<W: Write>(writer: &mut W, file: &ZstdFile, json: bool) -> Result<(), CliError> {
    if json {
        json::write(&mut *writer, file).map_err(CliError::Json)?;
        writer.write_all(b"\n").map_err(CliError::Output)?;
    } else {
        render::render(writer, file).map_err(CliError::Output)?;
    }

    Ok(())
}

#[derive(Debug)]
enum CliError {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    InputTooLarge {
        path: PathBuf,
        limit: u64,
        observed: u64,
    },
    Parse(ZstdError),
    Json(serde_json::Error),
    Output(io::Error),
}

impl CliError {
    fn is_broken_pipe(&self) -> bool {
        match self {
            Self::Json(source) => source.io_error_kind() == Some(io::ErrorKind::BrokenPipe),
            Self::Output(source) => source.kind() == io::ErrorKind::BrokenPipe,
            Self::Io { .. } | Self::InputTooLarge { .. } | Self::Parse(_) => false,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(
                    formatter,
                    "I/O error: failed to read {}: {source}",
                    path.display()
                )
            }
            Self::InputTooLarge {
                path,
                limit,
                observed,
            } => write!(
                formatter,
                "input too large: {} exceeded the {limit} bytes limit (observed at least {observed} bytes); use --max-input-bytes to raise the limit",
                path.display()
            ),
            Self::Parse(source @ ZstdError::ResourceLimitExceeded { resource, .. }) => {
                let flag = match resource {
                    ResourceLimitKind::Frames => "--max-frames",
                    ResourceLimitKind::BlocksPerFrame => "--max-blocks-per-frame",
                    ResourceLimitKind::TotalBlocks => "--max-total-blocks",
                };
                write!(
                    formatter,
                    "parse error: {source}; use {flag} to raise the limit"
                )
            }
            Self::Parse(source) => write!(formatter, "parse error: {source}"),
            Self::Json(source) => write!(formatter, "JSON serialization error: {source}"),
            Self::Output(source) => write!(formatter, "output error: {source}"),
        }
    }
}

impl std::error::Error for CliError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Parse(source) => Some(source),
            Self::Json(source) => Some(source),
            Self::Output(source) => Some(source),
            Self::InputTooLarge { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingWriter {
        kind: io::ErrorKind,
    }

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(self.kind))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn minimal_file() -> ZstdFile {
        zstdscope::inspect(&[0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x01, 0x00, 0x00]).unwrap()
    }

    #[test]
    fn text_output_write_failure_is_typed() {
        let mut writer = FailingWriter {
            kind: io::ErrorKind::Other,
        };
        let error = write_inspection(&mut writer, &minimal_file(), false).unwrap_err();

        assert!(matches!(error, CliError::Output(_)));
    }

    #[test]
    fn json_broken_pipe_is_classified_as_normal_pipe_closure() {
        let mut writer = FailingWriter {
            kind: io::ErrorKind::BrokenPipe,
        };
        let error = write_inspection(&mut writer, &minimal_file(), true).unwrap_err();

        assert!(error.is_broken_pipe());
    }
}
