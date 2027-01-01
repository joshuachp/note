use std::{io, process::ExitCode};

use clap::Parser;
use color_eyre::config::{HookBuilder, Theme};
use config::Config;
use eyre::WrapErr;
use tracing::{debug, trace};
use tracing_subscriber::{EnvFilter, Layer, layer::SubscriberExt, util::SubscriberInitExt};

use crate::{
    cli::{Cli, Command, ReviewCommand},
    color::use_color,
    diagnostic::add_snippet,
    edit::{journal, note, work},
    list::list_path,
};

mod backend;
mod cli;
mod color;
mod config;
mod diagnostic;
mod edit;
mod fuzzy;
mod list;
mod log;
mod notes;
mod output;
mod picker;
mod query;
mod render;
mod review;
mod show;
mod tui;

fn main() -> eyre::Result<ExitCode> {
    let cli = Cli::parse();

    // Both the errors and the logs are written to stderr
    let color = use_color(&io::stderr());

    let theme = if color { Theme::dark() } else { Theme::new() };
    HookBuilder::default().theme(theme).install()?;

    tracing_subscriber::registry()
        // Without a filter, to always have the spans in the errors
        .with(tracing_error::ErrorLayer::default())
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(io::stderr)
                .with_ansi(color)
                .with_filter(EnvFilter::from_default_env()),
        )
        .try_init()?;

    run(cli).map_err(|report| add_snippet(report, color))
}

fn run(cli: Cli) -> eyre::Result<ExitCode> {
    trace!("{:?}", cli);

    // Call before reading the config
    if let Some(Command::Utils { command }) = &cli.command {
        command.run()?;

        return Ok(ExitCode::SUCCESS);
    }

    let config = Config::read().wrap_err("couldn't read configuration")?;

    debug!("{:?}", config);

    match cli.command {
        Some(command) => match command {
            Command::Edit(edit) => note(&config, &edit.path),
            Command::Journal { date } => journal(&config, date.as_deref()),
            Command::Work { date } => work(&config, date.as_deref()),
            Command::Todo => note(&config, "todo"),
            Command::Search { content, output } => {
                picker::search(&config, content.as_deref(), output)
            }
            Command::Find { filename, output } => {
                picker::find(&config, filename.as_deref(), output)
            }
            Command::List { path, max_depth } => list_path(&config, path, max_depth),
            Command::Query { search, output } => picker::query(&config, search.as_deref(), output),
            Command::Show { path, width } => show::show(&config, &path, width),
            Command::Log { target } => log::log(&config, &target),
            Command::Review { command } => match command {
                ReviewCommand::List(args) => review::list(&config, &args),
                ReviewCommand::Start(args) => review::start(&config, &args),
                ReviewCommand::Check(output) => {
                    // The notes are already printed
                    if !review::check(&config, output)? {
                        return Ok(ExitCode::FAILURE);
                    }

                    Ok(())
                }
                ReviewCommand::Fix(args) => {
                    // The errors are already printed
                    if !review::fix(&config, &args)? {
                        return Ok(ExitCode::FAILURE);
                    }

                    Ok(())
                }
            },
            Command::Utils { .. } => {
                unreachable!("already matched");
            }
        },
        None => note(&config, "inbox"),
    }?;

    Ok(ExitCode::SUCCESS)
}
