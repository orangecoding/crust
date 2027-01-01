//! Stands in for Home Assistant: a server on this Mac that signs in who has the token, and answers
//! a few sentences the way the real one does. Its events have the form the real one sent on
//! 2026-12-29 and 2026-12-30.

use std::ffi::c_void;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::*;

/// The only one that is accepted. It has the form of a real one.
pub const TOKEN: &str = "stand-in.token.xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";
/// With this one it never stops talking, and says nothing that helps.
pub const CHATTER: &str = "chatter";
/// Added to what the browser sends, says the standard.
const MAGIC: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

unsafe extern "C" {
    fn CC_SHA1(data: *const c_void, length: u32, out: *mut u8) -> *mut u8;
}

pub struct StandIn {
    port: u16,
    heard: Arc<Mutex<Vec<String>>>,
    finished: Arc<Mutex<usize>>,
    tokens: Arc<Mutex<usize>>,
}

impl StandIn {
    pub fn start() -> StandIn {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let heard: Arc<Mutex<Vec<String>>> = Arc::default();
        let finished: Arc<Mutex<usize>> = Arc::default();
        let (all, slow) = (heard.clone(), finished.clone());
        let tokens: Arc<Mutex<usize>> = Arc::default();
        let signed = tokens.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (heard, finished) = (all.clone(), slow.clone());
                let tokens = signed.clone();
                // It ends with an error when the other side goes away.
                std::thread::spawn(move || serve(stream, &heard, &finished, &tokens));
            }
        });
        StandIn {
            port,
            heard,
            finished,
            tokens,
        }
    }

    pub fn address(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The sentences that have arrived, as the whole messages.
    pub fn heard(&self) -> Vec<String> {
        self.heard.lock().unwrap().clone()
    }

    /// How many times "slow" was carried out to the end.
    pub fn finished(&self) -> usize {
        *self.finished.lock().unwrap()
    }

    /// How many times somebody has shown a token, whether right or wrong.
    pub fn tokens(&self) -> usize {
        *self.tokens.lock().unwrap()
    }
}

fn serve(
    mut stream: TcpStream,
    heard: &Mutex<Vec<String>>,
    finished: &Mutex<usize>,
    tokens: &Mutex<usize>,
) -> Option<()> {
    shake_hands(&mut stream)?;
    write(
        &mut stream,
        r#"{"type":"auth_required","ha_version":"2026.12.4"}"#,
    )?;
    let auth = parse(&read(&mut stream)?)?;
    let token = text(&auth, "access_token")?;
    *tokens.lock().unwrap() += 1;
    if token == CHATTER {
        return chatter(&mut stream);
    }
    if token != TOKEN {
        let no = r#"{"type":"auth_invalid","message":"Invalid access token or password"}"#;
        return write(&mut stream, no);
    }
    write(
        &mut stream,
        r#"{"type":"auth_ok","ha_version":"2026.12.4"}"#,
    )?;
    loop {
        let message = read(&mut stream)?;
        let request = parse(&message)?;
        let id = member(&request, "id")?.downcast::<NSNumber>().ok()?;
        let id = id.integerValue();
        heard.lock().unwrap().push(message);
        let sentence = text(&*member(&request, "input")?, "text")?;
        let conversation = text(&request, "conversation_id").unwrap_or("conv-1".into());
        if sentence == "not possible" {
            let error = r#"{"code":"pipeline-not-found","message":"Pipeline not found"}"#;
            let result =
                format!(r#"{{"id":{id},"type":"result","success":false,"error":{error}}}"#);
            write(&mut stream, &result)?;
            continue;
        }
        let result = format!(r#"{{"id":{id},"type":"result","success":true,"result":null}}"#);
        write(&mut stream, &result)?;
        let connection = stream.try_clone().ok()?;
        let work = || {
            work(&connection)?;
            *finished.lock().unwrap() += 1;
            Some(())
        };
        answer(&mut stream, id, &sentence, &conversation, work)?;
    }
}

/// Goes on until the other side has had enough.
fn chatter(stream: &mut TcpStream) -> Option<()> {
    loop {
        write(stream, "not JSON")?;
        write(stream, r#"{"type":"event","event":{"type":"stt-start"}}"#)?;
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Takes two seconds. The real one stops what it is doing as soon as the connection is closed.
fn work(stream: &TcpStream) -> Option<()> {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let heard = stream.peek(&mut [0]);
    stream.set_read_timeout(None).ok()?;
    let is_quiet = heard.is_err_and(|e| matches!(e.kind(), TimedOut | WouldBlock));
    is_quiet.then_some(())
}

fn answer(
    stream: &mut TcpStream,
    id: isize,
    sentence: &str,
    conversation: &str,
    work: impl Fn() -> Option<()>,
) -> Option<()> {
    let mut tell = |kind: &str, data: &str| {
        let event = format!(r#"{{"type":"{kind}","data":{data}}}"#);
        write(
            stream,
            &format!(r#"{{"id":{id},"type":"event","event":{event}}}"#),
        )
    };
    let finish = |speech: &str, outcome: &str| {
        let speech = quoted(speech);
        format!(
            r#"{{"processed_locally":true,"intent_output":{{"response":{{"speech":{{"plain":{{"speech":{speech},"extra_data":null}}}},{outcome}}},"conversation_id":"{conversation}","continue_conversation":false}}}}"#
        )
    };
    let end = |speech: &str| finish(speech, r#""response_type":"action_done""#);
    let fail = |speech: &str, code: &str| {
        let outcome = format!(r#""response_type":"error","data":{{"code":"{code}"}}"#);
        finish(speech, &outcome)
    };
    let begin = format!(
        r#"{{"pipeline":"01b","language":"de","conversation_id":"{conversation}","runner_data":{{"stt_binary_handler_id":null,"timeout":300}}}}"#
    );
    tell("run-start", &begin)?;
    match sentence {
        "hang up" => return None,
        "late" => {
            tell("run-end", "null")?;
            std::thread::sleep(Duration::from_millis(100));
            let late = r#"{"code":"timeout","message":"Timeout running pipeline"}"#;
            return tell("error", late);
        }
        "chatter" => {
            tell("run-end", "null")?;
            return chatter(stream);
        }
        _ => tell("intent-start", r#"{"engine":"conversation.claude"}"#)?,
    }
    match sentence {
        "Wie spät ist es?" => tell("intent-end", &end("Es ist 17:54"))?,
        "pieces" => {
            for delta in [
                r#"{"role":"assistant"}"#,
                r#"{"content":"Moment."}"#,
                r#"{"role":"tool_result","content":"on"}"#,
                r#"{"role":"assistant","content":null}"#,
                r#"{"content":"Im Flur "}"#,
                r#"{"content":"ist es an."}"#,
            ] {
                tell(
                    "intent-progress",
                    &format!(r#"{{"chat_log_delta":{delta}}}"#),
                )?;
            }
            tell("intent-end", &end("Im Flur ist es an."))?;
        }
        "long" => tell("intent-end", &end(&"long ".repeat(400_000)))?,
        "silent" => tell("intent-end", &end(""))?,
        "error" => tell(
            "error",
            r#"{"code":"intent-failed","message":"Unexpected error"}"#,
        )?,
        "give up" => {
            let reason = "Potential policy violation detected";
            tell("intent-end", &fail(reason, "unknown"))?;
        }
        "give up silently" => tell("intent-end", &fail("", "unknown"))?,
        "gibberish" => {
            let reason = "Sorry, I couldn't understand that";
            tell("intent-end", &fail(reason, "no_intent_match"))?;
        }
        "slow" => {
            work()?;
            tell("intent-end", &end("That took a while"))?;
        }
        _ => tell("intent-end", &end(sentence))?,
    }
    tell("run-end", "null")
}

fn shake_hands(stream: &mut TcpStream) -> Option<()> {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).ok()?;
        request.push(byte[0]);
        if request[0] != b'G' {
            // Somebody wants a secure connection. What is left unread would cut the answer off.
            let _ = stream.read(&mut [0; 4096]);
            let no = b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(no);
            return None;
        }
    }
    let request = String::from_utf8(request).ok()?;
    assert!(request.starts_with("GET /api/websocket HTTP/1.1"));
    let key = request.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        (name.eq_ignore_ascii_case("sec-websocket-key")).then(|| value.trim())
    })?;
    let key = format!("{key}{MAGIC}");
    let mut hash = [0u8; 20];
    // SAFETY: A SHA-1 has 20 bytes.
    unsafe { CC_SHA1(key.as_ptr().cast(), key.len() as u32, hash.as_mut_ptr()) };
    let options = NSDataBase64EncodingOptions::empty();
    let accept = NSData::with_bytes(&hash).base64EncodedStringWithOptions(options);
    let reply = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(reply.as_bytes()).ok()
}

fn read(stream: &mut TcpStream) -> Option<String> {
    let mut head = [0; 2];
    stream.read_exact(&mut head).ok()?;
    if head[0] & 15 != 1 {
        return None;
    }
    let mut length = (head[1] & 127) as usize;
    if length == 126 {
        let mut more = [0; 2];
        stream.read_exact(&mut more).ok()?;
        length = u16::from_be_bytes(more) as usize;
    }
    let mut mask = [0; 4];
    stream.read_exact(&mut mask).ok()?;
    let mut text = vec![0; length];
    stream.read_exact(&mut text).ok()?;
    for (i, byte) in text.iter_mut().enumerate() {
        *byte ^= mask[i % 4];
    }
    String::from_utf8(text).ok()
}

fn write(stream: &mut TcpStream, text: &str) -> Option<()> {
    let mut frame = vec![0x81];
    match text.len() {
        n if n < 126 => frame.push(n as u8),
        n if n < 1 << 16 => {
            frame.push(126);
            frame.extend((n as u16).to_be_bytes());
        }
        n => {
            frame.push(127);
            frame.extend((n as u64).to_be_bytes());
        }
    }
    frame.extend(text.as_bytes());
    stream.write_all(&frame).ok()
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn parse(message: &str) -> Option<Retained<AnyObject>> {
    let data = NSData::with_bytes(message.as_bytes());
    let options = NSJSONReadingOptions::empty();
    NSJSONSerialization::JSONObjectWithData_options_error(&data, options).ok()
}

fn member(object: &AnyObject, name: &str) -> Option<Retained<AnyObject>> {
    let object = object.downcast_ref::<NSDictionary>()?;
    object.objectForKey(&NSString::from_str(name))
}

fn text(object: &AnyObject, name: &str) -> Option<String> {
    let text = member(object, name)?.downcast::<NSString>().ok()?;
    Some(text.to_string())
}
