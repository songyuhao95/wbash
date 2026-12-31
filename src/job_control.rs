use crate::children::BackgroundJob;
use std::ffi::OsString;

pub(crate) struct JobsOptions {
    pub format: char,
    pub state: char,
    pub execute: bool,
    pub first_operand: usize,
}

pub(crate) enum JobsOptionError {
    Invalid(char),
    ConflictingFormat,
}

pub(crate) fn jobs_options(arguments: &[OsString]) -> Result<JobsOptions, JobsOptionError> {
    let mut options = JobsOptions {
        format: ' ',
        state: ' ',
        execute: false,
        first_operand: 0,
    };
    while let Some(argument) = arguments
        .get(options.first_operand)
        .and_then(|argument| argument.to_str())
    {
        if argument == "--" {
            options.first_operand += 1;
            break;
        }
        let Some(flags) = argument.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            break;
        };
        for flag in flags.chars() {
            match flag {
                'l' | 'p' | 'n' => options.format = flag,
                'r' | 's' => options.state = flag,
                'x' if options.format == ' ' => options.execute = true,
                'x' => return Err(JobsOptionError::ConflictingFormat),
                _ => return Err(JobsOptionError::Invalid(flag)),
            }
        }
        options.first_operand += 1;
    }
    Ok(options)
}

pub(crate) fn available_job_id(jobs: &[BackgroundJob]) -> usize {
    (1..)
        .find(|id| jobs.iter().all(|job| job.internal || job.id != *id))
        .unwrap()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JobSpecError {
    NotFound,
    Ambiguous,
}

pub(crate) fn job_markers(jobs: &[BackgroundJob]) -> (Option<usize>, Option<usize>) {
    let select = |excluded| {
        jobs.iter()
            .enumerate()
            .filter(|(index, job)| {
                !job.internal && Some(*index) != excluded && (job.status.is_none() || !job.notified)
            })
            .max_by_key(|(index, job)| {
                let priority = if job.suspension.is_some() {
                    2
                } else if job.status.is_none() {
                    1
                } else {
                    0
                };
                (priority, job.activity, *index)
            })
            .map(|(index, _)| index)
    };
    let current = select(None);
    let previous = select(current).or(current);
    (current, previous)
}

pub(crate) fn resolve_job(
    jobs: &[BackgroundJob],
    specification: &str,
) -> Result<usize, JobSpecError> {
    let name = specification.strip_prefix('%').unwrap_or(specification);
    if specification.is_empty() {
        return Err(JobSpecError::NotFound);
    }
    let (current, previous) = job_markers(jobs);
    let selected = match name {
        "" | "%" | "+" => current,
        "-" => previous,
        _ if name.bytes().all(|character| character.is_ascii_digit()) => {
            name.parse::<usize>().ok().and_then(|id| {
                jobs.iter().position(|job| {
                    !job.internal && job.id == id && (job.status.is_none() || !job.notified)
                })
            })
        }
        _ => {
            let substring = name.strip_prefix('?');
            let pattern = substring.unwrap_or(name);
            let folded = pattern.to_lowercase();
            let mut matches = jobs.iter().enumerate().filter(|(_, job)| {
                !job.internal
                    && (job.status.is_none() || !job.notified)
                    && if substring.is_some() {
                        job.command.to_lowercase().contains(&folded)
                    } else {
                        job.command.starts_with(pattern)
                    }
            });
            let first = matches.next().map(|(index, _)| index);
            if matches.next().is_some() {
                return Err(JobSpecError::Ambiguous);
            }
            first
        }
    };
    selected.ok_or(JobSpecError::NotFound)
}
