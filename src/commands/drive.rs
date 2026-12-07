use crate::commands::knowledge::{connect, print_table};
use crate::credentials::Credentials;
use crate::error::{AppError, Result};
use crate::jarvice_chats::is_valid_chat_id;
use crate::jarvice_knowledge::api_error;
use crate::net::Client;
use crate::origin::auth_headers;
use crate::profiles::Selection;
use clap::Subcommand;
use reqwest::Url;
use serde_json::Value;

#[derive(Subcommand)]
pub enum DriveCommand {
    /// List Drives and legacy collections you can read
    List {
        #[arg(long)]
        json: bool,
    },
    /// List one directory page using the exact Drive ID
    Ls {
        drive_id: String,
        /// Absolute folder path (omit for the root)
        #[arg(long, conflicts_with = "folder_id")]
        path: Option<String>,
        /// Folder ID from a previous listing
        #[arg(long)]
        folder_id: Option<String>,
        /// Next cursor from a previous page of this directory
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

pub fn drive_command(
    client: &Client,
    creds: &Credentials,
    selection: &Selection,
    command: DriveCommand,
) -> Result<()> {
    let (host, bearer) = connect(client, creds, selection)?;
    let mut url = Url::parse(&format!("{host}/api/v1/knowledge/drive/read"))
        .map_err(|err| AppError::new(format!("Invalid Jarvice URL: {err}")))?;
    let (key, columns, json) = match command {
        DriveCommand::List { json } => ("collections", &["ID", "NAME"][..], json),
        DriveCommand::Ls {
            drive_id,
            path,
            folder_id,
            cursor,
            json,
        } => {
            if !is_valid_chat_id(&drive_id) {
                return Err(AppError::new("Invalid Drive ID."));
            }
            url.path_segments_mut()
                .expect("Jarvice URL accepts a path")
                .push(&drive_id);
            if let Some(path) = path {
                url.query_pairs_mut().append_pair("path", &path);
            }
            if let Some(folder_id) = folder_id {
                url.query_pairs_mut().append_pair("folder_id", &folder_id);
            }
            if let Some(cursor) = cursor {
                url.query_pairs_mut().append_pair("cursor", &cursor);
            }
            ("entries", &["KIND", "ID", "NAME"][..], json)
        }
    };
    let response = client.get(url.as_str(), &auth_headers(&bearer))?;
    if !response.ok() {
        return Err(api_error("Reading Drive", &response));
    }
    let result: Value = response.json()?;
    let items = result[key]
        .as_array()
        .ok_or_else(|| AppError::new("Unexpected Drive response."))?;
    if json {
        println!("{result}");
        return Ok(());
    }
    let rows = items
        .iter()
        .map(|item| {
            columns
                .iter()
                .map(|column| {
                    item[column.to_ascii_lowercase()]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()
                })
                .collect()
        })
        .collect::<Vec<_>>();
    print_table(columns, &rows);
    if let Some(next) = result["next"].as_str() {
        eprintln!("Next cursor: {next}");
    }
    Ok(())
}
