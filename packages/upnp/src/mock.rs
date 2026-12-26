//! A renderer over HTTP on a local port, with the habits of real ones.

#![allow(
    clippy::format_collect,
    clippy::option_if_let_else,
    clippy::significant_drop_tightening
)]

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use rupnp::Device;

/// What it answers to `GetPositionInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Times {
    Both,
    OnlyRelative,
    NotImplemented,
    /// Texts that aren't what they should be.
    Garbage,
}

/// What it does when it's told to pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pausing {
    Works,
    Refused,
    /// It says yes and goes on playing.
    Ignored,
}

/// What it does at the end of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Stops,
    /// It says that it's paused.
    Pauses,
    /// It says that it plays, and stays where it is.
    Stays,
    /// It plays the track again, unless it's told not to.
    Repeats,
    /// It plays the track again, and can't be told not to.
    AlwaysRepeats,
}

/// What it answers when it's asked to describe its volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Describing {
    Range,
    /// A description without one.
    NoRange,
    /// Nothing that can be read.
    Nothing,
}

/// Whether it answers at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    There,
    /// It closes every connection.
    Gone,
    /// It takes requests, and never answers them.
    Silent,
}

/// The habits of a renderer.
#[derive(Debug, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
pub struct Profile {
    /// It reports URIs still XML-escaped.
    pub escaped_uris: bool,
    pub times: Times,
    /// It keeps its URI after the end of a track.
    pub keeps_uri: bool,
    /// How long it is `TRANSITIONING` until it does what it's told.
    pub transition: Duration,
    /// The `AVTransport` and `RenderingControl` instances its `ConnectionManager` tells.
    /// Without, it has none, and its instances are 0. It refuses every other instance.
    pub instances: Option<(u32, u32)>,
    pub pausing: Pausing,
    /// Its lowest and highest volume and the step, if it has a volume control.
    pub volumes: Option<(u16, u16, u16)>,
    pub describing: Describing,
    pub refuses_volume: bool,
    pub ending: Ending,
    /// How long it takes until it answers that it loads a track, and that it plays it.
    pub answers_after: (Duration, Duration),
    /// Its `ConnectionManager` never answers.
    pub silent_connections: bool,
    /// The length of every track in seconds.
    pub length: f64,
    /// How many seconds of a track it plays in one.
    pub speed: f64,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            escaped_uris: false,
            times: Times::Both,
            keeps_uri: true,
            transition: Duration::ZERO,
            instances: None,
            pausing: Pausing::Works,
            volumes: Some((0, 100, 1)),
            describing: Describing::Range,
            refuses_volume: false,
            ending: Ending::Stops,
            answers_after: (Duration::ZERO, Duration::ZERO),
            silent_connections: false,
            length: 10.0,
            speed: 10.0,
        }
    }
}

/// What it does right now.
#[derive(Debug)]
pub struct State {
    profile: Profile,
    pub presence: Presence,
    /// `TransportState`
    pub transport: &'static str,
    /// The state it goes to, and when.
    next: Option<(Instant, &'static str)>,
    pub media_uri: Option<String>,
    pub track_uri: Option<String>,
    position: f64,
    since: Instant,
    /// Every action it was sent.
    pub actions: Vec<String>,
    /// The query of each track it was given.
    pub loaded: Vec<String>,
    /// Where it was told to seek to.
    pub seeks: Vec<String>,
    /// The volumes it was told.
    pub volumes: Vec<u16>,
    /// The volume it's at.
    pub volume: u16,
    /// Whether it plays each track once.
    plays_once: bool,
    /// How many bytes it adds to each answer.
    pub padding: usize,
}

impl State {
    /// Where it is in the track by now, in seconds.
    pub fn position(&self) -> f64 {
        if self.transport == "PLAYING" {
            let position = self
                .since
                .elapsed()
                .as_secs_f64()
                .mul_add(self.profile.speed, self.position);
            if self.profile.ending == Ending::Stays {
                position.min(self.profile.length)
            } else {
                position
            }
        } else {
            self.position
        }
    }

    pub fn enter(&mut self, transport: &'static str) {
        self.position = match transport {
            "STOPPED" => 0.0,
            _ => self.position(),
        };
        self.since = Instant::now();
        self.transport = transport;
        self.next = None;
    }

    fn change_to(&mut self, transport: &'static str) {
        if self.profile.transition.is_zero() {
            self.enter(transport);
        } else {
            self.enter("TRANSITIONING");
            self.next = Some((Instant::now() + self.profile.transition, transport));
        }
    }

    /// Lets the time since the last request pass.
    fn catch_up(&mut self) {
        if let Some((at, transport)) = self.next
            && Instant::now() >= at
        {
            self.enter(transport);
        }
        if self.transport == "PLAYING" && self.position() >= self.profile.length {
            match self.profile.ending {
                Ending::Stays => return,
                Ending::Pauses => {
                    self.enter("PAUSED_PLAYBACK");
                    self.position = self.profile.length;
                    return;
                }
                Ending::Repeats | Ending::AlwaysRepeats if !self.plays_once => {
                    self.position = 0.0;
                    self.since = Instant::now();
                    return;
                }
                _ => {}
            }
            self.enter("STOPPED");
            if !self.profile.keeps_uri {
                self.transport = "NO_MEDIA_PRESENT";
                self.media_uri = None;
                self.track_uri = None;
            }
        }
    }
}

/// The renderer. It answers until the test's process ends.
pub struct MockRenderer {
    port: u16,
    state: Arc<Mutex<State>>,
}

impl MockRenderer {
    pub fn start(profile: Profile) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            profile,
            presence: Presence::There,
            transport: "NO_MEDIA_PRESENT",
            next: None,
            media_uri: None,
            track_uri: None,
            position: 0.0,
            since: Instant::now(),
            actions: vec![],
            loaded: vec![],
            seeks: vec![],
            volumes: vec![],
            volume: profile
                .volumes
                .map_or(0, |(minimum, _, step)| minimum + step),
            plays_once: false,
            padding: 0,
        }));
        std::thread::spawn({
            let state = state.clone();
            move || {
                for stream in listener.incoming() {
                    let state = state.clone();
                    // A client that hangs up is none of the test's business
                    std::thread::spawn(move || drop(serve(&stream.unwrap(), &state)));
                }
            }
        });
        Self { port, state }
    }

    /// What it does by now.
    pub fn state(&self) -> MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap();
        state.catch_up();
        state
    }

    pub async fn device(&self) -> Device {
        let url = format!("http://127.0.0.1:{}/description.xml", self.port);
        Device::from_url(url.parse().unwrap()).await.unwrap()
    }
}

fn serve(stream: &TcpStream, state: &Mutex<State>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut path = String::new();
    reader.read_line(&mut path)?;
    let mut content_length = 0;
    let mut action = None;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => content_length = value.trim().parse().unwrap(),
            "soapaction" => action = Some(value.trim().trim_matches('"').to_string()),
            _ => {}
        }
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body)?;
    let body = String::from_utf8(body).unwrap();

    let presence = state.lock().unwrap().presence;
    match presence {
        Presence::There => {}
        Presence::Gone => return Ok(()),
        Presence::Silent => {
            std::thread::sleep(Duration::from_secs(60));
            return Ok(());
        }
    }

    let mut wait = Duration::ZERO;
    let answer = if let Some(action) = action {
        let (service, action) = action.rsplit_once('#').unwrap();
        let profile = state.lock().unwrap().profile;
        if action == "SetAVTransportURI" {
            wait = profile.answers_after.0;
        } else if action == "Play" {
            wait = profile.answers_after.1;
        } else if profile.silent_connections && service.contains(":ConnectionManager:") {
            wait = Duration::from_secs(60);
        }
        let mut state = state.lock().unwrap();
        state.catch_up();
        state.actions.push(action.to_string());
        state.act(service, action, &body).map(|values| {
            format!(
                r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
  <s:Body><u:{action}Response xmlns:u="{service}">{values}</u:{action}Response></s:Body>
</s:Envelope>"#
            )
        })
    } else if path.contains("/description.xml") {
        Some(description(&state.lock().unwrap().profile))
    } else {
        service_description(&state.lock().unwrap().profile)
    };
    std::thread::sleep(wait);
    let padding = " ".repeat(state.lock().unwrap().padding);

    let (status, body) = answer.map_or_else(
        || ("500 Internal Server Error", FAULT.to_string()),
        |answer| ("200 OK", answer),
    );
    let length = body.len() + padding.len();
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 {status}\r\n\
         Content-Type: text/xml; charset=\"utf-8\"\r\n\
         Content-Length: {length}\r\n\
         Connection: close\r\n\r\n{body}{padding}"
    )
}

const FAULT: &str = r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><s:Fault>
  <faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring>
  <detail><UPnPError xmlns="urn:schemas-upnp-org:control-1-0"><errorCode>701</errorCode></UPnPError></detail>
</s:Fault></s:Body></s:Envelope>"#;

fn description(profile: &Profile) -> String {
    let mut names = vec!["AVTransport"];
    if profile.volumes.is_some() {
        names.push("RenderingControl");
    }
    if profile.instances.is_some() {
        names.push("ConnectionManager");
    }
    let services = names
        .into_iter()
        .map(|name| {
            format!(
                "<service>\
                 <serviceType>urn:schemas-upnp-org:service:{name}:1</serviceType>\
                 <serviceId>urn:upnp-org:serviceId:{name}</serviceId>\
                 <SCPDURL>/{name}/scpd.xml</SCPDURL>\
                 <controlURL>/{name}/control</controlURL>\
                 <eventSubURL>/{name}/event</eventSubURL>\
                 </service>"
            )
        })
        .collect::<String>();
    format!(
        r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <device>
    <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
    <friendlyName>Mock Renderer</friendlyName>
    <manufacturer>MoosicBox</manufacturer>
    <modelName>Mock</modelName>
    <UDN>uuid:mock-renderer</UDN>
    <serviceList>{services}</serviceList>
  </device>
</root>"#
    )
}

/// The description of its `RenderingControl`.
fn service_description(profile: &Profile) -> Option<String> {
    let (minimum, maximum, step) = profile.volumes.unwrap();
    let range = match profile.describing {
        Describing::Range => format!(
            "<allowedValueRange><minimum>{minimum}</minimum><maximum>{maximum}</maximum>\
             <step>{step}</step></allowedValueRange>"
        ),
        Describing::NoRange => String::new(),
        Describing::Nothing => return None,
    };
    Some(format!(
        r#"<?xml version="1.0"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <actionList></actionList>
  <serviceStateTable><stateVariable sendEvents="no">
    <name>Volume</name><dataType>ui2</dataType>
    {range}
  </stateVariable></serviceStateTable>
</scpd>"#
    ))
}

/// The text of the argument `name` in `body`.
fn argument(body: &str, name: &str) -> String {
    let (_, rest) = body.split_once(&format!("<{name}>")).unwrap();
    let (value, _) = rest.split_once(&format!("</{name}>")).unwrap();
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// `seconds` as a time.
fn time(seconds: f64) -> String {
    let time = Duration::from_secs_f64(seconds).as_secs();
    format!("0:{:02}:{:02}", time / 60, time % 60)
}

impl State {
    /// Does an action. Returns the values it answers, or `None` to refuse it.
    fn act(&mut self, service: &str, action: &str, body: &str) -> Option<String> {
        if service.contains(":ConnectionManager:") {
            let (av_transport, rendering_control) = self.profile.instances.unwrap();
            return Some(match action {
                "GetCurrentConnectionIDs" => "<ConnectionIDs>3,4</ConnectionIDs>".to_string(),
                "GetCurrentConnectionInfo" if argument(body, "ConnectionID") == "3" => format!(
                    "<RcsID>{rendering_control}</RcsID><AVTransportID>{av_transport}</AVTransportID>"
                ),
                _ => return None,
            });
        }

        let (av_transport, rendering_control) = self.profile.instances.unwrap_or_default();
        let is_volume = service.contains(":RenderingControl:");
        let instance = if is_volume {
            rendering_control
        } else {
            av_transport
        };
        if argument(body, "InstanceID") != instance.to_string() {
            return None;
        }
        if is_volume {
            let (minimum, maximum, step) = self.profile.volumes?;
            if action == "GetVolume" && argument(body, "Channel") == "Master" {
                return Some(format!("<CurrentVolume>{}</CurrentVolume>", self.volume));
            }
            let volume = argument(body, "DesiredVolume").parse::<u16>().unwrap();
            if action != "SetVolume"
                || argument(body, "Channel") != "Master"
                || self.profile.refuses_volume
                || !(minimum..=maximum).contains(&volume)
                || (volume - minimum) % step != 0
            {
                return None;
            }
            self.volumes.push(volume);
            self.volume = volume;
            return Some(String::new());
        }
        self.act_on_transport(action, body)
    }

    fn act_on_transport(&mut self, action: &str, body: &str) -> Option<String> {
        match action {
            "GetTransportInfo" => {
                return Some(format!(
                    "<CurrentTransportState>{}</CurrentTransportState>\
                     <CurrentTransportStatus>OK</CurrentTransportStatus>\
                     <CurrentSpeed>1</CurrentSpeed>",
                    self.transport
                ));
            }
            "GetPositionInfo" => return Some(self.position_info()),
            "GetMediaInfo" => {
                return Some(format!(
                    "<NrTracks>1</NrTracks><MediaDuration>NOT_IMPLEMENTED</MediaDuration>\
                     <CurrentURI>{}</CurrentURI><CurrentURIMetaData></CurrentURIMetaData>",
                    self.reported(self.media_uri.as_deref())
                ));
            }
            "SetAVTransportURI" => {
                let uri = argument(body, "CurrentURI");
                self.loaded.push(uri.split_once('?').unwrap().1.to_string());
                self.media_uri = Some(uri.clone());
                self.track_uri = Some(uri);
                self.enter("STOPPED");
            }
            "Play" => {
                self.media_uri.as_ref()?;
                self.change_to("PLAYING");
            }
            "Pause" => match self.profile.pausing {
                Pausing::Works if self.transport == "PLAYING" => {
                    self.change_to("PAUSED_PLAYBACK");
                }
                Pausing::Works | Pausing::Refused => return None,
                Pausing::Ignored => {}
            },
            "Stop" => self.change_to("STOPPED"),
            "SetPlayMode" if self.profile.ending == Ending::Repeats => {
                self.plays_once = argument(body, "NewPlayMode") == "NORMAL";
            }
            "Seek" => {
                if self.transport != "PLAYING" || argument(body, "Unit") != "REL_TIME" {
                    return None;
                }
                let target = argument(body, "Target");
                self.position = target
                    .split(':')
                    .map(|part| part.parse::<f64>().unwrap())
                    .fold(0.0, |sum: f64, part| sum.mul_add(60.0, part));
                self.since = Instant::now();
                self.seeks.push(target);
            }
            _ => return None,
        }
        Some(String::new())
    }

    fn reported(&self, uri: Option<&str>) -> String {
        let uri = xml::escape::escape_str_attribute(uri.unwrap_or_default()).to_string();
        if self.profile.escaped_uris {
            xml::escape::escape_str_attribute(&uri).to_string()
        } else {
            uri
        }
    }

    fn position_info(&self) -> String {
        const UNKNOWN: &str = "NOT_IMPLEMENTED";
        let now = time(self.position());
        let length = time(self.profile.length);
        let (relative, absolute, length, metadata, count) = match self.profile.times {
            Times::Both => (now.as_str(), now.as_str(), length.as_str(), "", "0"),
            Times::OnlyRelative => (&*now, "0:00:00", &*length, UNKNOWN, "2147483647"),
            Times::NotImplemented => (UNKNOWN, UNKNOWN, UNKNOWN, UNKNOWN, UNKNOWN),
            Times::Garbage => ("::", "0:99999999999:x", "-1:00", "&lt;DIDL", "-7"),
        };
        format!(
            "<Track>1</Track><TrackDuration>{length}</TrackDuration>\
             <TrackMetaData>{metadata}</TrackMetaData><TrackURI>{}</TrackURI>\
             <RelTime>{relative}</RelTime><AbsTime>{absolute}</AbsTime>\
             <RelCount>{count}</RelCount><AbsCount>{count}</AbsCount>",
            self.reported(self.track_uri.as_deref())
        )
    }
}
