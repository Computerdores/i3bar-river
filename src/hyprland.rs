#![allow(clippy::collapsible_else_if)]

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use wayrs_client::Connection;
use wayrs_client::protocol::WlSeat;

use crate::config::HyprlandConfig;
use crate::event_loop;
use crate::event_loop::EventLoop;
use crate::output::Output;
use crate::pointer_btn::PointerBtn;
use crate::state::State;
use crate::utils::read_to_vec;

#[derive(Debug)]
pub struct Tag {
    pub id: i64,
    pub name: String,
    pub is_focused: bool,
    pub is_active: bool,
    pub is_urgent: bool,
}

pub struct HyprlandInfoProvider {
    ipc: Ipc,
    workspaces: Vec<IpcWorkspace>,
    active_id: i64,
    always_show_persistent: bool,
}

impl HyprlandInfoProvider {
    pub fn new(config: &HyprlandConfig) -> Option<Self> {
        let his = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
        let ipc = Ipc::new(&his)?;
        Some(Self {
            workspaces: ipc.query_sorted_workspaces().ok()?,
            active_id: ipc
                .query_json::<IpcWorkspace>("j/activeworkspace")
                .ok()?
                .id(),
            ipc,
            always_show_persistent: config.always_show_persistent,
        })
    }

    fn set_workspace(&self, id: i64) {
        let _ = self
            .ipc
            .exec(&format!("/dispatch hl.dsp.focus({{ workspace = {id} }})"));
    }

    fn get_workspace_name(&self, ws: &IpcWorkspace) -> String {
        let a = format!("m{}-", ws.monitorID.unwrap());
        if ws.name.starts_with(&a) {
            return ws.name[a.len()..].into();
        }
        ws.name.clone()
    }
}

impl HyprlandInfoProvider {
    pub fn register(&self, event_loop: &mut EventLoop) {
        event_loop.register_with_fd(self.ipc.sock2.as_raw_fd(), |ctx| {
            match hyprland_cb(ctx.conn, ctx.state) {
                Ok(()) => Ok(event_loop::Action::Keep),
                Err(e) => {
                    ctx.state.set_error(ctx.conn, "hyprland", e);
                    Ok(event_loop::Action::Unregister)
                }
            }
        });
    }

    pub fn get_tags(&self, output: &Output) -> Vec<Tag> {
        self.workspaces
            .iter()
            .filter(|ws| ws.monitor == output.name && ws.monitorID.is_some())
            .map(|ws| Tag {
                id: ws.id(),
                name: self.get_workspace_name(ws),
                is_focused: ws.id() == self.active_id,
                is_active: ws.windows > 0 || (self.always_show_persistent && ws.ispersistent),
                is_urgent: false,
            })
            .collect()
    }

    pub fn click_on_tag(
        &mut self,
        _: &mut Connection<State>,
        output: &Output,
        _: WlSeat,
        tag_id: Option<i64>,
        btn: PointerBtn,
    ) {
        match btn {
            PointerBtn::Left => {
                if let Some(tag_id) = tag_id {
                    self.set_workspace(tag_id);
                }
            }
            PointerBtn::WheelUp | PointerBtn::WheelDown => {
                if let Some(active_i) = self
                    .workspaces
                    .iter()
                    .position(|ws| ws.monitor == output.name && self.active_id == ws.id())
                {
                    if btn == PointerBtn::WheelUp {
                        if let Some(prev) = self.workspaces[..active_i]
                            .iter()
                            .rfind(|ws| ws.monitor == output.name)
                        {
                            self.set_workspace(prev.id());
                        }
                    } else {
                        if let Some(next) = self.workspaces[active_i..]
                            .iter()
                            .skip(1)
                            .find(|ws| ws.monitor == output.name)
                        {
                            self.set_workspace(next.id());
                        }
                    }
                }
            }
            _ => (),
        }
    }
}

fn hyprland_cb(conn: &mut Connection<State>, state: &mut State) -> io::Result<()> {
    let hyprland = &mut state.shared_state.wm_info_provider;
    let mut updated = false;
    loop {
        match hyprland.ipc.next_event() {
            Ok(event) => {
                let (event_type, data) = event.split_once(">>").unwrap();
                match event_type {
                    "workspace" => {
                        hyprland.active_id = data
                            .parse()
                            .expect("workspace id should be parsable to i64");
                        updated = true;
                    }
                    "focusedmon" => {
                        let (_monitor, active_ws) = data.split_once(',').ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "Too few fields in data")
                        })?;
                        hyprland.active_id = active_ws
                            .parse()
                            .expect("workspace id should be parsable to i64");
                        updated = true;
                    }
                    "createworkspace" | "openwindow" | "closewindow" | "movewindow"
                    | "moveworkspace" => {
                        hyprland.workspaces = hyprland.ipc.query_sorted_workspaces()?;
                        updated = true;
                    }
                    _ => {}
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e),
        }
    }
    if updated {
        state.tags_updated(conn, None);
    }
    Ok(())
}

struct Ipc {
    sock1_path: PathBuf,
    sock2: UnixStream,
    sock2_buf: Vec<u8>,
}

impl Ipc {
    fn new(his: &str) -> Option<Self> {
        let mut path = PathBuf::from(std::env::var("XDG_RUNTIME_DIR").ok()?);
        path.push("hypr");
        if !path.exists() {
            path.push("/tmp/hypr");
        }
        path.push(his);
        let sock1_path = path.join(".socket.sock");
        let sock2_path = path.join(".socket2.sock");
        let sock2 = UnixStream::connect(sock2_path).ok()?;
        sock2.set_nonblocking(true).ok()?;
        Some(Self {
            sock1_path,
            sock2,
            sock2_buf: Vec::new(),
        })
    }

    fn exec(&self, cmd: &str) -> io::Result<()> {
        let mut sock = UnixStream::connect(&self.sock1_path)?;
        sock.write_all(cmd.as_bytes())?;
        sock.flush()?;
        let mut buf = String::new();
        sock.read_to_string(&mut buf)?;
        if buf != "ok" {
            println!("exec '{cmd}' result: {buf}");
        }
        Ok(())
    }

    fn query_json<T: DeserializeOwned>(&self, cmd: &str) -> io::Result<T> {
        let mut sock = UnixStream::connect(&self.sock1_path)?;
        sock.write_all(cmd.as_bytes())?;
        sock.flush()?;

        // read to end, before socket closes; this is apparently not handled correctly by serde_json
        let mut buf = Vec::new();
        sock.read_to_end(&mut buf)?;

        // parse read data and return
        serde_json::from_slice(&buf).map_err(Into::into)
    }

    fn query_sorted_workspaces(&self) -> io::Result<Vec<IpcWorkspace>> {
        let workspaces = self.query_json::<Vec<IpcWorkspace>>("j/workspaces")?;
        let mut workspaces: Vec<_> = workspaces
            .into_iter()
            .filter(|ws| ws.r#type != "special")
            .collect();
        workspaces.sort_unstable_by_key(|x| x.id());
        Ok(workspaces)
    }

    fn next_event(&mut self) -> io::Result<String> {
        loop {
            if let Some(i) = memchr::memchr(b'\n', &self.sock2_buf) {
                let event = String::from_utf8_lossy(&self.sock2_buf[..i]).into_owned();
                self.sock2_buf.drain(..=i);
                return Ok(event);
            }
            if read_to_vec(&self.sock2, &mut self.sock2_buf)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "hyprland socked disconnected",
                ));
            }
        }
    }
}

#[allow(non_snake_case)]
#[derive(Debug, serde::Deserialize)]
struct IpcWorkspace {
    address: String,
    r#type: String,
    name: String,
    monitor: String,
    monitorID: Option<i64>, // TODO: can be null
    windows: u32,
    ispersistent: bool,
}

impl IpcWorkspace {
    fn id(&self) -> i64 {
        assert!(self.r#type == "normal");
        self.address.parse().unwrap()
    }
}
