use std::io::{self, IsTerminal, Write};

use clap::{Args, Subcommand};

use crate::commands::chat::resolve_jarvice;
use crate::credentials::Credentials;
use crate::error::{AppError, Result};
use crate::jarvice_project_rooms::{AssistantStatus, Member, ProjectRooms, Role, Room, RoomWrite};
use crate::net::Client;
use crate::profiles::Selection;

#[derive(Subcommand)]
pub enum ProjectRoomCommand {
    /// Create an empty shared room inside a private project
    Create {
        /// Project ID from the project URL
        project_id: String,
        /// Title for the new room
        title: String,
        #[command(flatten)]
        confirmation: ConfirmationArgs,
        /// Print machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// List shared rooms in a project
    List {
        /// Project ID from the project URL
        project_id: String,
        /// Print machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Read a room and its current audience in server order
    Read(RoomArgs),
    /// Post a message or mention the project assistant for the confirmed audience
    Post {
        #[command(flatten)]
        args: MessageArgs,
        /// Model for an explicit @monocle or @모노클 mention
        #[arg(long)]
        model: Option<String>,
    },
    /// Ask the project assistant to reply in the room
    Ask {
        #[command(flatten)]
        args: MessageArgs,
        /// Base assistant model to use
        #[arg(long)]
        model: String,
    },
}

#[derive(Args)]
pub struct RoomArgs {
    /// Project ID from the project URL
    project_id: String,
    /// Room ID from project-room list
    room_id: String,
    /// Print machine-readable JSON
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct MessageArgs {
    #[command(flatten)]
    room: RoomArgs,
    /// Plain-text message to post in the room
    message: String,
    #[command(flatten)]
    confirmation: ConfirmationArgs,
}

#[derive(Args)]
pub struct ConfirmationArgs {
    /// Confirm an expected reader. Repeat once for each current reader
    #[arg(long, value_name = "MEMBER_ID")]
    confirm_audience: Vec<String>,
    /// Reuse this UUID when retrying the same operation after an uncertain result
    #[arg(long, value_parser = parse_request_id)]
    request_id: Option<String>,
}

pub fn project_room_command(
    client: &Client,
    creds: &Credentials,
    selection: &Selection,
    command: ProjectRoomCommand,
) -> Result<()> {
    let (_, url, bearer) = resolve_jarvice(client, creds)?;
    let rooms = ProjectRooms {
        client,
        base_url: &url,
        bearer: &bearer,
    };
    selection.announce(creds);
    match command {
        ProjectRoomCommand::Create {
            project_id,
            title,
            confirmation,
            json,
        } => create(&rooms, &project_id, &title, confirmation, json),
        ProjectRoomCommand::List { project_id, json } => {
            let cards = rooms.list(&project_id)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&cards)?);
            } else {
                for card in cards {
                    println!("{}\t{}", card.id.escape_debug(), card.title.escape_debug());
                }
            }
            Ok(())
        }
        ProjectRoomCommand::Read(args) => {
            print_room(&rooms.read(&args.project_id, &args.room_id)?, args.json)
        }
        ProjectRoomCommand::Post { args, model } => {
            let model = match (mentions_project_assistant(&args.message), model.as_deref()) {
                (true, None) => {
                    return Err(AppError::new(
                        "Mentioning the project assistant requires --model.",
                    ))
                }
                (false, Some(_)) => {
                    return Err(AppError::new(
                        "Use --model with @monocle or @모노클, or use project-room ask.",
                    ))
                }
                (_, model) => model,
            };
            send(&rooms, args, model)
        }
        ProjectRoomCommand::Ask { args, model } => send(&rooms, args, Some(&model)),
    }
}

fn mentions_project_assistant(text: &str) -> bool {
    fn handle_char(ch: char) -> bool {
        ch.is_alphanumeric() || matches!(ch, '_' | '@' | '/' | '\\' | '-')
    }

    text.match_indices('@').any(|(index, _)| {
        let previous = text[..index].chars().next_back();
        if previous.is_some_and(|ch| handle_char(ch) || ch == '.') {
            return false;
        }
        let after_at = &text[index + 1..];
        let Some(suffix) = after_at
            .strip_prefix("monocle")
            .or_else(|| after_at.strip_prefix("모노클"))
        else {
            return false;
        };
        let mut following = suffix.chars();
        match following.next() {
            None => true,
            Some('.') => !following.next().is_some_and(char::is_alphanumeric),
            Some(ch) => !handle_char(ch),
        }
    })
}

fn create(
    rooms: &ProjectRooms<'_>,
    project: &str,
    title: &str,
    confirmation: ConfirmationArgs,
    json: bool,
) -> Result<()> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 160 {
        return Err(AppError::new("The title must be 1 to 160 characters."));
    }
    let request_id = confirmation.request_id.unwrap_or_else(new_request_id);
    for attempt in 0..2 {
        let audience = rooms.audience(project)?;
        confirm_audience(
            &audience.project_name,
            title,
            &audience.members,
            &confirmation.confirm_audience,
            "Create a shared room. Project members can read earlier room messages after joining.",
            "Create this room?",
        )?;
        if attempt == 0 {
            eprintln!("Request ID: {request_id}");
        }
        match rooms.create(&audience, &request_id, title).map_err(|err| {
            AppError::new(format!(
                "{err} If retrying this same room, use --request-id {request_id}."
            ))
        })? {
            RoomWrite::Saved(room) => return print_room(&room, json),
            RoomWrite::AudienceChanged if attempt == 0 => {
                eprintln!(
                    "The audience changed. Confirm the current readers before creating the room."
                );
            }
            RoomWrite::AudienceChanged => break,
        }
    }
    Err(AppError::new(
        "The audience changed again. Check the project before trying again.",
    ))
}

fn send(rooms: &ProjectRooms<'_>, args: MessageArgs, model: Option<&str>) -> Result<()> {
    let model = model.map(str::trim);
    if model.is_some_and(|model| model.is_empty() || model.chars().count() > 255) {
        return Err(AppError::new("The model must be 1 to 255 characters."));
    }
    let message = args.message.trim();
    if message.is_empty() || message.chars().count() > 4000 {
        return Err(AppError::new("The message must be 1 to 4000 characters."));
    }
    let request_id = args.confirmation.request_id.unwrap_or_else(new_request_id);
    let action = match model {
        Some(model) => format!(
            "Ask the project assistant using {}. The reply is visible to these readers.",
            model.escape_debug()
        ),
        None => "Post a message without asking the project assistant.".to_owned(),
    };
    let read = || rooms.read(&args.room.project_id, &args.room.room_id);
    let mut room = read()?;
    let mut can_retry = true;
    loop {
        confirm_audience(
            &room.project_name,
            &room.title,
            &room.members,
            &args.confirmation.confirm_audience,
            &action,
            "Send to these readers?",
        )?;
        if can_retry {
            eprintln!("Request ID: {request_id}");
        }
        match rooms
            .append(&room, &request_id, message, model)
            .map_err(|err| {
                AppError::new(format!(
                    "{err} If retrying this same message, use --request-id {request_id}."
                ))
            })? {
            RoomWrite::Saved(room) => {
                let sent = room.messages.iter().find(|entry| entry.id == request_id).ok_or_else(|| {
                    AppError::new(format!("The server did not confirm the message. If retrying, use --request-id {request_id}."))
                })?;
                if model.is_some()
                    && !matches!(sent.assistant_status, Some(AssistantStatus::Answered))
                {
                    let status = if matches!(sent.assistant_status, Some(AssistantStatus::Pending))
                    {
                        "The assistant reply is pending."
                    } else {
                        "The assistant did not reply."
                    };
                    return Err(AppError::new(format!(
                        "The message was posted. {status} Use project-room read to check the room."
                    )));
                }
                return print_room(&room, args.room.json);
            }
            RoomWrite::AudienceChanged if can_retry => {
                eprintln!("The audience changed. Confirm the current readers before sending.");
                room = read()?;
                can_retry = false;
            }
            RoomWrite::AudienceChanged => {
                return Err(AppError::new(
                    "The audience changed again. Read the room before trying again.",
                ));
            }
        }
    }
}

fn confirm_audience(
    project: &str,
    title: &str,
    members: &[Member],
    confirmed: &[String],
    action: &str,
    prompt: &str,
) -> Result<()> {
    eprintln!(
        "{} / {}\nCurrent readers:\n{}\n{action}",
        project.escape_debug(),
        title.escape_debug(),
        audience(members)
    );
    let mut current: Vec<&str> = members.iter().map(|member| member.id.as_str()).collect();
    current.sort_unstable();
    if current.is_empty()
        || current[0].is_empty()
        || current.windows(2).any(|pair| pair[0] == pair[1])
    {
        return Err(AppError::new("The server did not return a valid audience."));
    }
    if !confirmed.is_empty() {
        let mut expected: Vec<&str> = confirmed.iter().map(String::as_str).collect();
        expected.sort_unstable();
        if expected == current {
            return Ok(());
        }
        return Err(AppError::new(
            "The confirmed audience does not match the current readers.",
        ));
    }
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err(AppError::new(
            "Repeat --confirm-audience with each current reader's ID to send without a terminal.",
        ));
    }
    eprint!("{prompt} [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Err(AppError::new("Canceled."));
    }
    Ok(())
}

fn audience(members: &[Member]) -> String {
    members
        .iter()
        .map(|person| {
            format!(
                "  {} ({})",
                person.name.escape_debug(),
                person.id.escape_debug()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn print_room(room: &Room, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(room)?);
        return Ok(());
    }
    println!(
        "{} / {}\nCurrent readers:\n{}",
        room.project_name.escape_debug(),
        room.title.escape_debug(),
        audience(&room.members)
    );
    for message in &room.messages {
        let author = match message.role {
            Role::Assistant => "Project assistant",
            Role::User => message
                .author_id
                .as_deref()
                .map(|id| {
                    room.members
                        .iter()
                        .find(|member| member.id == id)
                        .map_or(id, |member| member.name.as_str())
                })
                .unwrap_or("Unknown author"),
        };
        println!("\n{}:", author.escape_debug());
        for line in message.content.lines() {
            println!("  {}", line.escape_debug());
        }
    }
    Ok(())
}

fn parse_request_id(value: &str) -> std::result::Result<String, String> {
    let valid = value.len() == 36
        && value.bytes().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        });
    if valid {
        Ok(value.to_ascii_lowercase())
    } else {
        Err("expected a hyphenated UUID".into())
    }
}

fn new_request_id() -> String {
    let mut bytes: [u8; 16] = rand::random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::with_capacity(36);
    for (i, byte) in bytes.into_iter().enumerate() {
        use std::fmt::Write as _;
        if matches!(i, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        write!(&mut id, "{byte:02x}").expect("writing to a String cannot fail");
    }
    id
}
