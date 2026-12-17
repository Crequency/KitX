//! 本地 IPC 客户端（stdio NDJSON，协议 1）。
//!
//! 供 CLI 的 `--ipc <command>` 使用：启动一个外部 Node 进程（如 `kitx-node`），
//! 等 `ready`，按 `id` 关联响应。stdout 只读协议帧；子进程 stderr 继承到当前进程。

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use kitx_node::wire::{self, PROTOCOL_VERSION};
use kitx_standard::json::JsonValue;

#[derive(Debug, Clone)]
pub enum IpcError {
    /// 启动失败、管道断开、EOF、非法 JSON 等传输层错误（CLI 退出码 10）。
    Transport(String),
    /// Node 回的结构化错误帧（`error` 对象按 spec/07）。
    Remote { error: JsonValue, exit_code: i32 },
}

impl IpcError {
    pub fn exit_code(&self) -> i32 {
        match self {
            IpcError::Transport(_) => 10,
            IpcError::Remote { exit_code, .. } => *exit_code,
        }
    }

    pub fn message(&self) -> String {
        match self {
            IpcError::Transport(message) => message.clone(),
            IpcError::Remote { error, .. } => error
                .lookup("message")
                .and_then(JsonValue::as_str)
                .unwrap_or("remote error")
                .to_string(),
        }
    }

    pub fn code(&self) -> &str {
        match self {
            IpcError::Transport(_) => "transport.closed",
            IpcError::Remote { error, .. } => error
                .lookup("code")
                .and_then(JsonValue::as_str)
                .unwrap_or("protocol.error"),
        }
    }
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IpcError::Transport(message) => formatter.write_str(message),
            IpcError::Remote { error, .. } => {
                let code = error
                    .lookup("code")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("error");
                let message = error
                    .lookup("message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("");
                write!(formatter, "{code}: {message}")
            }
        }
    }
}

pub struct IpcClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    ready: JsonValue,
    next_id: u64,
}

impl IpcClient {
    /// 从命令行字符串（简单空白/引号切分）启动 Node。
    pub fn spawn_command_line(command_line: &str) -> Result<Self, IpcError> {
        let parts = split_command_line(command_line);
        let Some((program, args)) = parts.split_first() else {
            return Err(IpcError::Transport("--ipc command is empty".to_string()));
        };
        Self::spawn(program, args)
    }

    pub fn spawn(program: &str, args: &[String]) -> Result<Self, IpcError> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| {
                IpcError::Transport(format!("cannot start node process {program}: {error}"))
            })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| IpcError::Transport("node stdin is unavailable".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| IpcError::Transport("node stdout is unavailable".to_string()))?;
        let mut client = IpcClient {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            ready: JsonValue::Null,
            next_id: 1,
        };
        let ready = client.read_frame().map_err(|error| {
            IpcError::Transport(format!("node did not send a ready frame: {error}"))
        })?;
        if ready.lookup("event").and_then(JsonValue::as_str) != Some("ready") {
            return Err(IpcError::Transport(
                "node did not send a ready frame first".to_string(),
            ));
        }
        client.ready = ready;
        Ok(client)
    }

    pub fn ready(&self) -> &JsonValue {
        &self.ready
    }

    fn read_frame(&mut self) -> Result<JsonValue, String> {
        loop {
            let mut line = String::new();
            let read = self
                .stdout
                .read_line(&mut line)
                .map_err(|error| format!("read failed: {error}"))?;
            if read == 0 {
                return Err("node closed stdout".to_string());
            }
            let trimmed = line.trim_end_matches(|ch| ch == '\n' || ch == '\r');
            if trimmed.trim().is_empty() {
                continue;
            }
            return kitx_standard::json::parse_json(trimmed)
                .map_err(|error| format!("node sent invalid JSON: {error}"));
        }
    }

    fn send_frame(&mut self, frame: &JsonValue) -> Result<(), IpcError> {
        let line = wire::to_line(frame);
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(IpcError::Transport("node stdin is closed".to_string()));
        };
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush())
            .map_err(|error| IpcError::Transport(format!("cannot write to node stdin: {error}")))
    }

    fn allocate_id(&mut self) -> String {
        let id = format!("cli-{}", self.next_id);
        self.next_id += 1;
        id
    }

    /// 发送一个控制请求并等它的响应帧（忽略事件帧）。
    pub fn request(
        &mut self,
        method: &str,
        params: Option<JsonValue>,
    ) -> Result<JsonValue, IpcError> {
        let id = self.allocate_id();
        let mut pairs: Vec<(&str, JsonValue)> = vec![
            ("protocol", wire::number(PROTOCOL_VERSION as i64)),
            ("id", wire::string(&id)),
            ("method", wire::string(method)),
        ];
        if let Some(params) = params {
            pairs.push(("params", params));
        }
        self.send_frame(&wire::object(pairs))?;
        loop {
            let frame = self.read_frame().map_err(IpcError::Transport)?;
            if frame.lookup("id").and_then(JsonValue::as_str) == Some(id.as_str()) {
                return interpret_frame(frame);
            }
            // 其它调用（例如并发 invoke 的结果/事件）忽略；事件帧没有 id。
        }
    }

    /// 发 invoke；若给了 `cancel_after_ms`，等待后发 cancel 帧，再等 invoke 的结果帧。
    /// 返回 `(invoke_frame, optional_cancel_frame)`。
    pub fn invoke(
        &mut self,
        invoke_params: JsonValue,
        cancel_after_ms: Option<u64>,
    ) -> Result<(JsonValue, Option<JsonValue>), IpcError> {
        let request_id = self.allocate_id();
        let frame = wire::object(vec![
            ("protocol", wire::number(PROTOCOL_VERSION as i64)),
            ("id", wire::string(&request_id)),
            ("method", wire::string("invoke")),
            ("params", invoke_params),
        ]);
        self.send_frame(&frame)?;

        let Some(delay) = cancel_after_ms else {
            return self.wait_for_id(&request_id).map(|frame| (frame, None));
        };

        let cancel_id = self.allocate_id();
        let cancel_frame = wire::object(vec![
            ("protocol", wire::number(PROTOCOL_VERSION as i64)),
            ("id", wire::string(&cancel_id)),
            ("method", wire::string("cancel")),
            (
                "params",
                wire::object(vec![("requestId", wire::string(&request_id))]),
            ),
        ]);
        // 先等 delay，再发 cancel；等待期间 Node 可能已经输出结果帧（留在管道缓冲里）。
        std::thread::sleep(std::time::Duration::from_millis(delay));
        self.send_frame(&cancel_frame)?;

        let mut cancel_response = None;
        let mut invoke_response = None;
        while invoke_response.is_none() {
            let frame = self.read_frame().map_err(IpcError::Transport)?;
            let frame_id = frame.lookup("id").and_then(JsonValue::as_str);
            if frame_id == Some(request_id.as_str()) {
                invoke_response = Some(interpret_frame(frame)?);
            } else if frame_id == Some(cancel_id.as_str()) {
                cancel_response = Some(interpret_frame(frame)?);
            }
        }
        Ok((invoke_response.unwrap_or(JsonValue::Null), cancel_response))
    }

    fn wait_for_id(&mut self, id: &str) -> Result<JsonValue, IpcError> {
        loop {
            let frame = self.read_frame().map_err(IpcError::Transport)?;
            if frame.lookup("id").and_then(JsonValue::as_str) == Some(id) {
                return interpret_frame(frame);
            }
        }
    }

    /// 发 shutdown 后关闭管道并等子进程退出（有限时）。
    pub fn shutdown(mut self) -> i32 {
        let _ = self.request("shutdown", None);
        self.stdin.take();
        match self.child.wait() {
            Ok(status) => status.code().unwrap_or(0),
            Err(_) => 10,
        }
    }
}

impl Drop for IpcClient {
    fn drop(&mut self) {
        // 子进程可能仍在等 stdin；关闭 stdin 让它走 EOF 收尾。不能在这里 wait（可能阻塞）。
        // Child 被 drop 时不会杀进程；stdin 字段在结构体 drop 时关闭。
    }
}

fn interpret_frame(frame: JsonValue) -> Result<JsonValue, IpcError> {
    if let Some(error) = frame.lookup("error") {
        let exit_code = error
            .lookup("code")
            .and_then(JsonValue::as_str)
            .and_then(kitx_standard::error::exit_code_for)
            .map(|code| code as i32)
            .unwrap_or(70);
        return Err(IpcError::Remote {
            error: error.clone(),
            exit_code,
        });
    }
    Ok(frame)
}

pub fn split_command_line(line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in line.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    parts.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}
