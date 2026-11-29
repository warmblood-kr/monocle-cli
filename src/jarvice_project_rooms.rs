//! Explicitly scoped access to Jarvice's shared project conversations.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{AppError, Result};
use crate::jarvice_chats::is_valid_chat_id;
use crate::net::{Client, Resp};
use crate::origin::auth_headers;

#[derive(Deserialize, Serialize)]
pub struct RoomCard {
    pub id: String,
    pub title: String,
    #[serde(default)]
    project_collaborative: bool,
}

#[derive(Deserialize, Serialize)]
pub struct Room {
    pub id: String,
    pub project_id: String,
    pub project_name: String,
    pub title: String,
    pub members: Vec<Member>,
    pub messages: Vec<Message>,
}

#[derive(Deserialize, Serialize)]
pub struct Member {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize)]
pub struct ProjectAudience {
    project_id: String,
    pub project_name: String,
    pub members: Vec<Member>,
}

#[derive(Deserialize, Serialize)]
pub struct Message {
    pub id: String,
    pub author_id: Option<String>,
    pub role: Role,
    pub content: String,
    pub assistant_status: Option<AssistantStatus>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantStatus {
    Pending,
    Answered,
    Failed,
}

pub struct ProjectRooms<'a> {
    pub client: &'a Client,
    pub base_url: &'a str,
    pub bearer: &'a str,
}

pub enum RoomWrite {
    Saved(Room),
    AudienceChanged,
}

impl ProjectRooms<'_> {
    fn project_path(&self, project: &str) -> Result<String> {
        if !is_valid_chat_id(project) {
            return Err(AppError::new("Invalid project ID."));
        }
        Ok(format!("{}/api/v1/projects/{project}", self.base_url))
    }

    fn room_path(&self, project: &str, room: &str) -> Result<String> {
        if !is_valid_chat_id(room) {
            return Err(AppError::new("Invalid project room ID."));
        }
        Ok(format!(
            "{}/collaborative-chats/{room}",
            self.project_path(project)?
        ))
    }

    pub fn audience(&self, project: &str) -> Result<ProjectAudience> {
        let url = format!(
            "{}/collaborative-chats/audience",
            self.project_path(project)?
        );
        let resp = self.client.get(&url, &auth_headers(self.bearer))?;
        check_status(&resp)?;
        let audience: ProjectAudience = resp.json_redacted("Project audience")?;
        if audience.project_id != project {
            return Err(AppError::new(
                "Audience response did not match the requested project.",
            ));
        }
        Ok(audience)
    }

    pub fn create(
        &self,
        audience: &ProjectAudience,
        request_id: &str,
        title: &str,
    ) -> Result<RoomWrite> {
        let project = &audience.project_id;
        let url = format!("{}/collaborative-chats", self.project_path(project)?);
        self.write(&url, project, None, &json!({
            "request_id": request_id,
            "audience_ids": audience.members.iter().map(|member| &member.id).collect::<Vec<_>>(),
            "title": title,
        }))
    }

    pub fn list(&self, project: &str) -> Result<Vec<RoomCard>> {
        let url = format!(
            "{}/chats?include_collaborative=true",
            self.project_path(project)?
        );
        let resp = self.client.get(&url, &auth_headers(self.bearer))?;
        check_status(&resp)?;
        let mut rooms: Vec<RoomCard> = resp.json_redacted("Project room listing")?;
        rooms.retain(|room| room.project_collaborative);
        Ok(rooms)
    }

    pub fn read(&self, project: &str, room: &str) -> Result<Room> {
        let url = self.room_path(project, room)?;
        parse_room(
            &self.client.get(&url, &auth_headers(self.bearer))?,
            project,
            Some(room),
        )
    }

    pub fn append(
        &self,
        room: &Room,
        request_id: &str,
        content: &str,
        model: Option<&str>,
    ) -> Result<RoomWrite> {
        let url = format!("{}/messages", self.room_path(&room.project_id, &room.id)?);
        let mut payload = json!({
            "request_id": request_id,
            "audience_ids": room.members.iter().map(|member| &member.id).collect::<Vec<_>>(),
            "content": content,
            "ask_assistant": model.is_some(),
        });
        if let Some(model) = model {
            payload["model"] = json!(model);
        }
        self.write(&url, &room.project_id, Some(&room.id), &payload)
    }

    fn write(
        &self,
        url: &str,
        project: &str,
        room: Option<&str>,
        payload: &Value,
    ) -> Result<RoomWrite> {
        let resp =
            self.client
                .post_json_once_no_redirect(url, &auth_headers(self.bearer), payload)?;
        if resp.status == 409 {
            let conflict: Value = resp.json_redacted("Project room conflict")?;
            if conflict.pointer("/detail/code").and_then(Value::as_str)
                == Some("project_chat_audience_changed")
            {
                return Ok(RoomWrite::AudienceChanged);
            }
        }
        parse_room(&resp, project, room).map(RoomWrite::Saved)
    }
}

fn parse_room(resp: &Resp, project: &str, id: Option<&str>) -> Result<Room> {
    check_status(resp)?;
    let room: Room = resp.json_redacted("Project room")?;
    if room.project_id != project
        || !is_valid_chat_id(&room.id)
        || id.is_some_and(|id| room.id != id)
    {
        return Err(AppError::new(
            "Project room response did not match the requested room.",
        ));
    }
    Ok(room)
}

fn check_status(resp: &Resp) -> Result<()> {
    match resp.status {
        401 | 403 | 404 => Err(AppError::new(
            "Project or room is unavailable to this profile.",
        )),
        _ if resp.ok() => Ok(()),
        status => Err(AppError::new(format!(
            "Project room API returned HTTP {status}."
        ))),
    }
}
