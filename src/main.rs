mod audio;
mod commands;
mod model;

use commands::{Command, CHANGELOG_URL, VERSION};
use model::{Completion, GuildState, Track};
use serenity::{
    all::{
        ActivityData, ChannelId, CreateEmbed, CreateMessage, GatewayIntents, GuildId, Message,
        OnlineStatus, Ready,
    },
    async_trait,
    client::{Context, EventHandler},
    gateway::ShardManager,
    prelude::Client,
};
use songbird::{
    events::{
        CoreEvent, Event, EventContext, EventData, EventHandler as VoiceEventHandler, TrackEvent,
    },
    input::RawAdapter,
    tracks::{PlayMode, TrackHandle},
    SerenityInit,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    env,
    fs::OpenOptions,
    sync::{Arc, OnceLock},
    time::Duration,
};
use symphonia_core::io::ReadOnlySource;
use tokio::sync::{mpsc, Mutex};

#[derive(Default)]
struct Player {
    state: GuildState,
    handle: Option<TrackHandle>,
    channel: Option<ChannelId>,
    epoch: u64,
    requests: VecDeque<PlayRequest>,
    worker: Option<tokio::task::AbortHandle>,
    connecting: bool,
    waiting_disconnect: bool,
    session: Option<String>,
    call: Option<Arc<Mutex<songbird::Call>>>,
    voice_channel: Option<ChannelId>,
    voice_revision: u64,
    deferred_disconnect: Option<VoiceDisconnect>,
    terminal_during_join: Option<(u64, Option<String>)>,
    shard_manager: Arc<OnceLock<Arc<ShardManager>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DisconnectSource {
    Gateway,
    Driver,
}

struct VoiceDisconnect {
    epoch: u64,
    revision: u64,
    session: String,
    channel: ChannelId,
    call: std::sync::Weak<Mutex<songbird::Call>>,
    source: DisconnectSource,
}

impl VoiceDisconnect {
    fn matches(&self, player: &Player, current: Option<&Arc<Mutex<songbird::Call>>>) -> bool {
        self.epoch == player.epoch
            && self.revision == player.voice_revision
            && player.session.as_deref() == Some(self.session.as_str())
            && player.voice_channel == Some(self.channel)
            && self.call.upgrade().is_some_and(|call| {
                player
                    .call
                    .as_ref()
                    .is_some_and(|owned| Arc::ptr_eq(owned, &call))
                    && current.is_some_and(|current| Arc::ptr_eq(current, &call))
            })
    }

    fn requires_cleanup(&self, cached_connected: bool) -> bool {
        self.source == DisconnectSource::Driver || !cached_connected
    }
}
struct PlayRequest {
    query: String,
    voice: ChannelId,
    channel: ChannelId,
    epoch: u64,
}
impl Player {
    fn command_refusal(&self) -> Option<&'static str> {
        self.connecting.then_some(
            "⏳ I’m connecting to voice. Please try again once the connection attempt finishes.",
        )
    }

    fn enqueue_play(&mut self, query: String, voice: ChannelId, channel: ChannelId) -> bool {
        self.requests.push_back(PlayRequest {
            query,
            voice,
            channel,
            epoch: self.epoch,
        });
        let start_worker = self.worker.is_none();
        if start_worker {
            // Close the window before the spawned worker gets its first poll.
            self.connecting = true;
        }
        start_worker
    }

    fn next_play_request(&mut self) -> Option<PlayRequest> {
        let request = self.requests.pop_front();
        self.connecting = request.is_some();
        request
    }

    fn finish_connecting(&mut self, epoch: u64) -> bool {
        if self.epoch != epoch {
            return false;
        }
        self.connecting = false;
        true
    }

    async fn update_presence(&self, ctx: &Context, title: &str) {
        let Some(manager) = self.shard_manager.get() else {
            presence(ctx, title);
            return;
        };
        if let Some(runner) = manager.runners.lock().await.get(&ctx.shard_id) {
            let messenger = runner.as_ref();
            messenger.set_activity(Some(ActivityData::playing(title)));
        }
    }

    fn forget_voice(&mut self) {
        self.session = None;
        self.call = None;
        self.voice_channel = None;
        self.deferred_disconnect = None;
    }

    fn defer_disconnect(&mut self, event: VoiceDisconnect) {
        // A cached gateway join can supersede a gateway leave, but is not proof
        // that the audio driver recovered.
        if event.source == DisconnectSource::Driver
            || self
                .deferred_disconnect
                .as_ref()
                .is_none_or(|pending| pending.source == DisconnectSource::Gateway)
        {
            self.deferred_disconnect = Some(event);
        }
    }

    fn take_current_disconnect(
        &mut self,
        current: Option<&Arc<Mutex<songbird::Call>>>,
        cached_connected: bool,
    ) -> bool {
        self.deferred_disconnect.take().is_some_and(|event| {
            event.matches(self, current) && event.requires_cleanup(cached_connected)
        })
    }

    fn cancel_session(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.requests.clear();
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
        self.connecting = false;
        self.state.stop();
        if let Some(handle) = self.handle.take() {
            let _ = handle.stop();
        }
        self.channel = None;
        self.forget_voice();
        self.terminal_during_join = None;
        self.waiting_disconnect = false;
    }
}

#[test]
fn stop_is_refused_from_play_acceptance_until_the_join_finishes() {
    let mut player = Player::default();
    assert_eq!(player.command_refusal(), None);
    assert!(player.enqueue_play("song".into(), ChannelId::new(1), ChannelId::new(2)));
    let refusal =
        Some("⏳ I’m connecting to voice. Please try again once the connection attempt finishes.");
    assert_eq!(player.command_refusal(), refusal);

    let request = player.next_play_request().unwrap();
    assert_eq!(player.command_refusal(), refusal);
    assert!(!player.finish_connecting(request.epoch.wrapping_add(1)));
    assert_eq!(player.command_refusal(), refusal);

    assert!(player.finish_connecting(request.epoch));
    assert_eq!(player.command_refusal(), None);
    player.cancel_session();
    assert_ne!(player.epoch, request.epoch);
}

#[tokio::test]
async fn timed_out_join_releases_gate_for_a_replacement_request() {
    let mut player = Player::default();
    assert!(player.enqueue_play("first".into(), ChannelId::new(1), ChannelId::new(2)));
    let expired = player.next_play_request().unwrap();
    assert!(
        tokio::time::timeout(Duration::ZERO, std::future::pending::<()>())
            .await
            .is_err()
    );
    assert!(player.finish_connecting(expired.epoch));
    assert!(player.command_refusal().is_none());

    player.cancel_session();
    assert!(player.enqueue_play("retry".into(), ChannelId::new(1), ChannelId::new(2)));
    assert!(!player.finish_connecting(expired.epoch));
    assert!(player.command_refusal().is_some());
}

#[test]
fn session_cancellation_invalidates_pending_requests_and_old_track_events() {
    let mut player = Player::default();
    player.requests.push_back(PlayRequest {
        query: "first".into(),
        voice: ChannelId::new(1),
        channel: ChannelId::new(2),
        epoch: player.epoch,
    });
    let old_epoch = player.epoch;
    let generation = player.state.start(Track {
        url: "url".into(),
        title: "title".into(),
        thumbnail: None,
    });
    player.cancel_session();
    assert_ne!(player.epoch, old_epoch);
    assert!(player.requests.is_empty());
    assert_eq!(player.state.complete(generation), Completion::Stale);
}

#[tokio::test]
async fn disconnect_rejects_stale_session_epoch_call_and_channel() {
    let guild = songbird::id::GuildId(std::num::NonZeroU64::new(1).unwrap());
    let user = songbird::id::UserId(std::num::NonZeroU64::new(2).unwrap());
    let call = Arc::new(Mutex::new(songbird::Call::standalone(guild, user)));
    let replacement = Arc::new(Mutex::new(songbird::Call::standalone(guild, user)));
    let mut p = Player {
        session: Some("current".into()),
        voice_channel: Some(ChannelId::new(3)),
        call: Some(call.clone()),
        ..Player::default()
    };
    let event = VoiceDisconnect {
        epoch: p.epoch,
        revision: p.voice_revision,
        session: "current".into(),
        channel: ChannelId::new(3),
        call: Arc::downgrade(&call),
        source: DisconnectSource::Gateway,
    };
    assert!(event.matches(&p, Some(&call)));
    assert!(!event.matches(&p, Some(&replacement)));
    p.voice_channel = Some(ChannelId::new(4));
    assert!(!event.matches(&p, Some(&call)));
    p.voice_channel = Some(event.channel);
    p.session = Some("replacement".into());
    assert!(!event.matches(&p, Some(&call)));
    p.session = Some(event.session.clone());
    p.voice_revision += 1;
    assert!(!event.matches(&p, Some(&call)));
    p.voice_revision = event.revision;
    p.epoch += 1;
    assert!(!event.matches(&p, Some(&call)));
}

#[tokio::test]
async fn disconnect_during_lookup_is_checked_before_playback() {
    let guild = songbird::id::GuildId(std::num::NonZeroU64::new(1).unwrap());
    let user = songbird::id::UserId(std::num::NonZeroU64::new(2).unwrap());
    let call = Arc::new(Mutex::new(songbird::Call::standalone(guild, user)));
    let channel = ChannelId::new(3);
    let mut player = Player {
        session: Some("current".into()),
        voice_channel: Some(channel),
        call: Some(call.clone()),
        ..Player::default()
    };
    let event = |source| VoiceDisconnect {
        epoch: 0,
        revision: 0,
        session: "current".into(),
        channel,
        call: Arc::downgrade(&call),
        source,
    };

    // The gateway supplies a session ID even when the cache had no prior member state.
    assert_eq!(gateway_leave_session(None, "current"), Some("current"));
    assert_eq!(gateway_leave_session(None, ""), None);
    assert_eq!(
        gateway_leave_session(Some((None, "current")), "current"),
        None
    );
    player.defer_disconnect(event(DisconnectSource::Gateway));
    assert!(player.take_current_disconnect(Some(&call), false));

    player.defer_disconnect(event(DisconnectSource::Gateway));
    assert!(!player.take_current_disconnect(Some(&call), true));

    // A terminal driver failure is still relevant while the gateway thinks we joined.
    player.defer_disconnect(event(DisconnectSource::Driver));
    player.defer_disconnect(event(DisconnectSource::Gateway));
    assert!(player.take_current_disconnect(Some(&call), true));

    player.defer_disconnect(event(DisconnectSource::Driver));
    player.voice_revision += 1;
    assert!(!player.take_current_disconnect(Some(&call), true));
}

#[test]
fn startup_failure_advances_queue_without_repeating_loop() {
    let mut p = Player::default();
    let track = |title: &str| Track {
        url: title.into(),
        title: title.into(),
        thumbnail: None,
    };
    let failed = p.state.start(track("bad"));
    p.state.looping = true;
    p.state.queue.push_back(track("next"));
    assert_eq!(startup_failure_next(&mut p), Some(track("next")));
    assert_eq!(p.state.complete(failed), Completion::Stale);
    assert_eq!(startup_failure_next(&mut p), None);
}
type TerminalSender = mpsc::UnboundedSender<(u64, Option<String>)>;
type Players = Arc<Mutex<HashMap<GuildId, (Arc<Mutex<Player>>, TerminalSender)>>>;

struct Bot {
    players: Players,
    notifications: Arc<Mutex<HashSet<ChannelId>>>,
    shard_manager: Arc<OnceLock<Arc<ShardManager>>>,
    updates_started: std::sync::atomic::AtomicBool,
}

async fn send(ctx: &Context, channel: ChannelId, text: impl AsRef<str>) {
    let result = channel.say(&ctx.http, text.as_ref()).await;
    report_send_failure(ctx, channel, result).await;
}

async fn send_embed(ctx: &Context, channel: ChannelId, embed: CreateEmbed) {
    let result = channel
        .send_message(&ctx.http, CreateMessage::new().embed(embed))
        .await;
    report_send_failure(ctx, channel, result).await;
}

async fn report_send_failure(ctx: &Context, channel: ChannelId, result: serenity::Result<Message>) {
    if let Err(error) = result {
        log::error!("Message send failed for channel {channel}: {error}");
        let fallback = format!("⚠️ Error: {error}");
        let fallback = if fallback.encode_utf16().count() <= 2000 {
            fallback.as_str()
        } else {
            "⚠️ Error: Could not send the response."
        };
        if let Err(error) = channel.say(&ctx.http, fallback).await {
            log::warn!("Could not report message failure in channel {channel}: {error}");
        }
    }
}

fn playback_reply_in_dm(command: &Command<'_>) -> &'static str {
    match command {
        Command::Simple("skip") => "Nothing playing!",
        Command::Simple("stop") => "❌ Not in a voice channel.",
        Command::Simple("pause") => "❌ Nothing to pause.",
        Command::Simple("resume") => "❌ Nothing to resume.",
        Command::Volume(_) => "❌ Nothing playing.",
        _ => "⚠️ Error: Command raised an exception: AttributeError: 'NoneType' object has no attribute 'id'",
    }
}

#[cfg(test)]
#[test]
fn playback_commands_preserve_dm_replies() {
    for (command, expected) in [
        (Command::Simple("skip"), "Nothing playing!"),
        (Command::Simple("stop"), "❌ Not in a voice channel."),
        (Command::Simple("pause"), "❌ Nothing to pause."),
        (Command::Simple("resume"), "❌ Nothing to resume."),
        (Command::Volume(50), "❌ Nothing playing."),
        (Command::Play("song"), "⚠️ Error: Command raised an exception: AttributeError: 'NoneType' object has no attribute 'id'"),
    ] {
        assert_eq!(playback_reply_in_dm(&command), expected);
    }
}

fn report_startup_error(error: serenity::Error) {
    let invalid_token = match &error {
        serenity::Error::Gateway(serenity::gateway::GatewayError::InvalidAuthentication) => true,
        serenity::Error::Http(error) => error
            .status_code()
            .is_some_and(|status| status.as_u16() == 401),
        _ => false,
    };
    if invalid_token {
        log::error!("Invalid Discord token. Please check your .env file.");
    } else {
        log::error!("Unexpected error: {error}");
        log::error!("Please check your configuration and try again.");
    }
}
fn presence(ctx: &Context, title: &str) {
    ctx.set_activity(Some(ActivityData::playing(title)));
}

async fn resolve(query: &str) -> Result<Track, String> {
    let output = tokio::time::timeout(
        Duration::from_secs(60),
        tokio::process::Command::new("yt-dlp")
            .args([
                "--ignore-config",
                "--no-playlist",
                "--default-search",
                "ytsearch",
                "-f",
                "bestaudio/best",
                "--dump-single-json",
                "--skip-download",
                "--quiet",
                "--",
                query,
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "❌ Could not fetch audio: request timed out".to_owned())?
    .map_err(|e| format!("❌ Could not fetch audio: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "❌ Could not fetch audio: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|e| format!("⚠️ Error: {e}"))?;
    model::extract_track(&value).map_err(|e| format!("❌ {e}"))
}

struct Finished {
    tx: mpsc::UnboundedSender<(u64, Option<String>)>,
    generation: u64,
    error: bool,
    terminal: audio::Terminal,
}
struct VoiceDisconnected {
    player: std::sync::Weak<Mutex<Player>>,
    call: std::sync::Weak<Mutex<songbird::Call>>,
    manager: std::sync::Weak<songbird::Songbird>,
    shards: Arc<OnceLock<Arc<ShardManager>>>,
    shard_id: serenity::all::ShardId,
    guild: GuildId,
    epoch: u64,
    revision: u64,
    session: String,
    channel: ChannelId,
}
#[async_trait]
impl VoiceEventHandler for VoiceDisconnected {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let EventContext::DriverDisconnect(data) = ctx else {
            return None;
        };
        use songbird::events::context_data::DisconnectReason;
        if data.session_id != self.session
            || data.channel_id.0.get() != self.channel.get()
            || data.reason.is_none()
            || matches!(
                data.reason,
                Some(DisconnectReason::Requested | DisconnectReason::AttemptDiscarded)
            )
        {
            return None;
        }
        if let (Some(player), Some(manager)) = (self.player.upgrade(), self.manager.upgrade()) {
            let mut p = player.lock().await;
            let event = VoiceDisconnect {
                epoch: self.epoch,
                revision: self.revision,
                session: self.session.clone(),
                channel: self.channel,
                call: self.call.clone(),
                source: DisconnectSource::Driver,
            };
            if !event.matches(&p, manager.get(self.guild).as_ref()) {
                return None;
            }
            if p.worker.is_some() {
                p.defer_disconnect(event);
                return None;
            }
            close_voice(&mut p, &manager, self.guild).await;
            if let Some(shards) = self.shards.get() {
                if let Some(runner) = shards.runners.lock().await.get(&self.shard_id) {
                    runner
                        .as_ref()
                        .set_activity(Some(ActivityData::playing(".help for commands")));
                }
            }
        }
        None
    }
}

fn bot_in_voice(ctx: &Context, guild: GuildId) -> bool {
    let bot = ctx.cache.current_user().id;
    guild.to_guild_cached(&ctx.cache).is_some_and(|guild| {
        guild
            .voice_states
            .get(&bot)
            .is_some_and(|voice| voice.channel_id.is_some())
    })
}

fn gateway_leave_session<'a>(
    old: Option<(Option<ChannelId>, &'a str)>,
    new_session: &'a str,
) -> Option<&'a str> {
    let session = match old {
        Some((Some(_), session)) => session,
        Some((None, _)) => return None,
        None => new_session,
    };
    (!session.is_empty()).then_some(session)
}

async fn close_voice(player: &mut Player, manager: &songbird::Songbird, guild: GuildId) {
    let owned = player.call.clone();
    player.cancel_session();
    if let Some(owned) = owned {
        if manager
            .get(guild)
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &owned))
        {
            if let Err(error) = manager.remove(guild).await {
                log::warn!("Voice disconnect cleanup failed for guild {guild}: {error}");
            }
        }
    }
}

async fn voice_ready(
    ctx: &Context,
    guild: GuildId,
    player: &mut Player,
    manager: &songbird::Songbird,
) -> bool {
    let current = manager.get(guild);
    if player.take_current_disconnect(current.as_ref(), bot_in_voice(ctx, guild)) {
        return false;
    }
    let Some(call) = current.filter(|current| {
        player
            .call
            .as_ref()
            .is_some_and(|owned| Arc::ptr_eq(owned, current))
    }) else {
        return false;
    };
    let call = call.lock().await;
    call.current_connection().is_some_and(|connection| {
        player.session.as_deref() == Some(connection.session_id.as_str())
            && player.voice_channel == Some(ChannelId::new(connection.channel_id.0.get()))
    })
}
async fn reconcile_request_voice(
    ctx: &Context,
    guild: GuildId,
    player: &mut Player,
    manager: &songbird::Songbird,
) -> bool {
    if voice_ready(ctx, guild, player, manager).await {
        return true;
    }
    // The worker owns this cleanup, so cancel_session must not abort it.
    player.worker.take();
    close_voice(player, manager, guild).await;
    player.update_presence(ctx, ".help for commands").await;
    false
}

const VOICE_LOST: &str = "❌ Voice connection was lost. Please try `.play` again.";

#[async_trait]
impl VoiceEventHandler for Finished {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let error = match ctx {
            EventContext::Track(tracks) => {
                tracks.first().and_then(|(state, _)| match &state.playing {
                    PlayMode::Errored(error) => Some(error.to_string()),
                    _ => None,
                })
            }
            _ => None,
        }
        .or_else(|| {
            self.terminal
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|status| status.as_ref().err().cloned())
        })
        .or_else(|| self.error.then(|| "Unknown playback error".to_owned()));
        let _ = self.tx.send((self.generation, error));
        None
    }
}

async fn start_track(
    ctx: &Context,
    guild: GuildId,
    player: &mut Player,
    track: Track,
    looped: bool,
    tx: mpsc::UnboundedSender<(u64, Option<String>)>,
) {
    let manager = songbird::get(ctx).await.expect("voice manager registered");
    let executable = env::var("FFMPEG_EXECUTABLE").unwrap_or_else(|_| "ffmpeg".into());
    let mut next = Some((track, looped));
    let mut reported = false;
    while let Some((track, looped)) = next {
        let generation = player.state.start(track.clone());
        player.handle = None;
        let call = manager.get(guild);
        let child = match &call {
            Some(_) => audio::spawn(&executable, &track.url),
            None => Err(std::io::Error::other("voice connection is unavailable")),
        };
        let child = match child {
            Ok(c) => c,
            Err(e) => {
                if !reported {
                    if let Some(ch) = player.channel {
                        let ctx = ctx.clone();
                        tokio::spawn(async move {
                            send(&ctx, ch, format!("❌ Failed to create audio source: {e}")).await;
                        });
                    }
                    reported = true;
                }
                next = startup_failure_next(player).map(|track| (track, false));
                continue;
            }
        };
        let terminal = child.terminal();
        let input = RawAdapter::new(ReadOnlySource::new(child), 48_000, 2).into();
        let call = call.expect("call checked before source creation");
        let mut audio_track = songbird::tracks::Track::new(input);
        audio_track.events.add_event(
            EventData::new(
                Event::Track(TrackEvent::End),
                Finished {
                    tx: tx.clone(),
                    generation,
                    error: false,
                    terminal: terminal.clone(),
                },
            ),
            Duration::ZERO,
        );
        audio_track.events.add_event(
            EventData::new(
                Event::Track(TrackEvent::Error),
                Finished {
                    tx: tx.clone(),
                    generation,
                    error: true,
                    terminal,
                },
            ),
            Duration::ZERO,
        );
        let handle = call.lock().await.play_only(audio_track);
        player.handle = Some(handle);
        let activity = if looped {
            format!("🔁 {}", track.title)
        } else {
            track.title.clone()
        };
        player.update_presence(ctx, &activity).await;
        let prefix = if looped {
            "🔁 Looping"
        } else {
            "Now playing"
        };
        if let Some(ch) = player.channel {
            let ctx = ctx.clone();
            tokio::spawn(async move {
                if let Some(url) = track.thumbnail {
                    let embed = CreateEmbed::new()
                        .description(format!("{prefix} **{}**", track.title))
                        .image(url);
                    send_embed(&ctx, ch, embed).await;
                } else {
                    send(&ctx, ch, format!("{prefix} **{}**", track.title)).await;
                }
            });
        }
        return;
    }
    if player.worker.is_some() || !player.requests.is_empty() {
        player.waiting_disconnect = true;
    } else {
        player.channel = None;
        player.forget_voice();
        if manager.get(guild).is_some() {
            if let Err(e) = manager.remove(guild).await {
                log::warn!("Idle voice cleanup failed: {e}");
            }
        }
        player.update_presence(ctx, ".help for commands").await;
    }
}

fn startup_failure_next(player: &mut Player) -> Option<Track> {
    player.state.current = None;
    player.state.paused = false;
    player.state.generation = player.state.generation.wrapping_add(1);
    // A locally unstartable source cannot use the normal loop retry path.
    player.state.queue.pop_front()
}

async fn advance(
    ctx: &Context,
    guild: GuildId,
    player: &mut Player,
    generation: u64,
    error: Option<String>,
    tx: mpsc::UnboundedSender<(u64, Option<String>)>,
) {
    if player.state.generation != generation || player.state.current.is_none() {
        return;
    }
    if player.connecting {
        // A channel move can temporarily replace Songbird's connection details.
        // Let the join settle before attempting to start another track.
        player
            .terminal_during_join
            .get_or_insert((generation, error));
        return;
    }
    if let Some(manager) = songbird::get(ctx).await {
        if !voice_ready(ctx, guild, player, &manager).await {
            close_voice(player, &manager, guild).await;
            player.update_presence(ctx, ".help for commands").await;
            return;
        }
    }
    advance_ready(ctx, guild, player, generation, error, tx).await;
}

async fn advance_ready(
    ctx: &Context,
    guild: GuildId,
    player: &mut Player,
    generation: u64,
    error: Option<String>,
    tx: TerminalSender,
) {
    let completion = player.state.complete(generation);
    if completion == Completion::Stale {
        return;
    }
    if let (Some(error), Some(ch)) = (error, player.channel) {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            send(&ctx, ch, format!("❌ Audio playback error: {error}")).await;
        });
    }
    match completion {
        Completion::Play(track, looped) => start_track(ctx, guild, player, track, looped, tx).await,
        Completion::Disconnect => {
            player.handle = None;
            if player.worker.is_none() && player.requests.is_empty() {
                player.channel = None;
                player.forget_voice();
                player.update_presence(ctx, ".help for commands").await;
                if let Some(manager) = songbird::get(ctx).await {
                    if let Err(e) = manager.remove(guild).await {
                        log::warn!("Voice disconnect failed: {e}");
                    }
                }
            } else {
                player.waiting_disconnect = true;
            }
        }
        Completion::Stale => (),
    }
}

impl Bot {
    async fn player(
        &self,
        guild: GuildId,
        ctx: &Context,
    ) -> (
        Arc<Mutex<Player>>,
        mpsc::UnboundedSender<(u64, Option<String>)>,
    ) {
        let mut players = self.players.lock().await;
        // A mailbox is tied to the guild for all terminal events.
        if let Some(entry) = players.get(&guild) {
            return entry.clone();
        }
        let player = Arc::new(Mutex::new(Player {
            shard_manager: self.shard_manager.clone(),
            ..Player::default()
        }));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let p = Arc::downgrade(&player);
        let context = ctx.clone();
        let sender = tx.downgrade();
        tokio::spawn(async move {
            while let Some((generation, error)) = rx.recv().await {
                let (Some(p), Some(sender)) = (p.upgrade(), sender.upgrade()) else {
                    break;
                };
                let mut p = p.lock().await;
                advance(&context, guild, &mut p, generation, error, sender).await;
            }
        });
        players.insert(guild, (player.clone(), tx.clone()));
        (player, tx)
    }
}

async fn track_call(
    ctx: &Context,
    guild: GuildId,
    manager: &Arc<songbird::Songbird>,
    player: &Arc<Mutex<Player>>,
    call: Arc<Mutex<songbird::Call>>,
    epoch: u64,
    expected_channel: ChannelId,
) -> bool {
    let mut p = player.lock().await;
    if p.epoch != epoch
        || !manager
            .get(guild)
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &call))
    {
        return false;
    }
    let mut guard = call.lock().await;
    let Some(connection) = guard.current_connection() else {
        return false;
    };
    let session = connection.session_id.clone();
    let voice_channel = ChannelId::new(connection.channel_id.0.get());
    if voice_channel != expected_channel {
        return false;
    }
    if p.session.as_deref() != Some(&session)
        || p.voice_channel != Some(voice_channel)
        || !p
            .call
            .as_ref()
            .is_some_and(|owned| Arc::ptr_eq(owned, &call))
    {
        p.voice_revision = p.voice_revision.wrapping_add(1);
        guard.add_global_event(
            Event::Core(CoreEvent::DriverDisconnect),
            VoiceDisconnected {
                player: Arc::downgrade(player),
                call: Arc::downgrade(&call),
                manager: Arc::downgrade(manager),
                shards: p.shard_manager.clone(),
                shard_id: ctx.shard_id,
                guild,
                epoch,
                revision: p.voice_revision,
                session: session.clone(),
                channel: voice_channel,
            },
        );
    }
    p.session = Some(session);
    p.call = Some(call.clone());
    p.voice_channel = Some(voice_channel);
    if let Some(event) = p.deferred_disconnect.take() {
        if event.matches(&p, Some(&call)) && event.requires_cleanup(bot_in_voice(ctx, guild)) {
            p.deferred_disconnect = Some(event);
        }
    }
    true
}

async fn process_requests(
    ctx: Context,
    guild: GuildId,
    player: std::sync::Weak<Mutex<Player>>,
    tx: TerminalSender,
) {
    loop {
        let Some(player) = player.upgrade() else {
            return;
        };
        let manager = songbird::get(&ctx).await.expect("voice manager registered");
        let request = {
            let mut p = player.lock().await;
            if p.deferred_disconnect.is_some()
                && !reconcile_request_voice(&ctx, guild, &mut p, &manager).await
            {
                return;
            }
            match p.next_play_request() {
                Some(r) => r,
                None => {
                    p.worker = None;
                    if p.waiting_disconnect && p.handle.is_none() {
                        p.waiting_disconnect = false;
                        close_voice(&mut p, &manager, guild).await;
                        p.update_presence(&ctx, ".help for commands").await;
                    }
                    return;
                }
            }
        };
        let previous_channel = match manager.get(guild) {
            Some(call) => call
                .lock()
                .await
                .current_connection()
                .map(|c| ChannelId::new(c.channel_id.0.get())),
            None => None,
        };
        // Even in the same channel, Songbird checks the audio driver and can
        // reconnect it if the gateway session survived a driver failure.
        let joined =
            tokio::time::timeout(Duration::from_secs(10), manager.join(guild, request.voice)).await;
        let error = match joined {
            Err(_) | Ok(Err(songbird::error::JoinError::TimedOut)) => {
                Some("❌ Connection to voice channel timed out. Please try again.".to_owned())
            }
            Ok(Err(e)) => Some(format!("❌ Voice connection failed: {e}")),
            Ok(Ok(call)) => {
                if track_call(
                    &ctx,
                    guild,
                    &manager,
                    &player,
                    call,
                    request.epoch,
                    request.voice,
                )
                .await
                {
                    None
                } else {
                    Some("❌ Voice connection failed. Please try again.".to_owned())
                }
            }
        };
        if let Some(error) = error {
            if player.lock().await.epoch != request.epoch {
                continue;
            }
            let restored = if let Some(previous) =
                previous_channel.filter(|channel| *channel != request.voice)
            {
                let restored =
                    tokio::time::timeout(Duration::from_secs(10), manager.join(guild, previous))
                        .await;
                match restored {
                    Ok(Ok(call)) => {
                        track_call(
                            &ctx,
                            guild,
                            &manager,
                            &player,
                            call,
                            request.epoch,
                            previous,
                        )
                        .await
                    }
                    _ => false,
                }
            } else {
                false
            };
            let mut p = player.lock().await;
            if !p.finish_connecting(request.epoch) {
                continue;
            }
            if !restored {
                if previous_channel.is_some() {
                    p.epoch = p.epoch.wrapping_add(1);
                    p.requests.clear();
                    p.state.stop();
                    if let Some(handle) = p.handle.take() {
                        let _ = handle.stop();
                    }
                    p.channel = None;
                    p.forget_voice();
                    p.terminal_during_join = None;
                    p.waiting_disconnect = false;
                }
                if manager.get(guild).is_some() {
                    if let Err(e) = manager.remove(guild).await {
                        log::warn!("Voice join cleanup failed: {e}");
                    }
                }
            } else if !reconcile_request_voice(&ctx, guild, &mut p, &manager).await {
                drop(p);
                send(&ctx, request.channel, error).await;
                return;
            } else if let Some((generation, error)) = p.terminal_during_join.take() {
                advance_ready(&ctx, guild, &mut p, generation, error, tx.clone()).await;
            }
            drop(p);
            send(&ctx, request.channel, error).await;
            continue;
        }
        {
            let mut p = player.lock().await;
            if !p.finish_connecting(request.epoch) {
                continue;
            }
            if !reconcile_request_voice(&ctx, guild, &mut p, &manager).await {
                drop(p);
                send(&ctx, request.channel, VOICE_LOST).await;
                return;
            }
            if let Some((generation, error)) = p.terminal_during_join.take() {
                advance_ready(&ctx, guild, &mut p, generation, error, tx.clone()).await;
            }
        }
        let track = resolve(&request.query).await;
        let mut p = player.lock().await;
        if p.epoch != request.epoch {
            continue;
        }
        if !reconcile_request_voice(&ctx, guild, &mut p, &manager).await {
            drop(p);
            send(&ctx, request.channel, VOICE_LOST).await;
            return;
        }
        let track = match track {
            Ok(t) => t,
            Err(e) => {
                if previous_channel.is_none() && p.handle.is_none() && p.requests.is_empty() {
                    let same_call = p
                        .call
                        .as_ref()
                        .zip(manager.get(guild).as_ref())
                        .is_some_and(|(owned, current)| Arc::ptr_eq(owned, current));
                    if same_call {
                        if let Err(error) = manager.remove(guild).await {
                            log::warn!("Idle voice cleanup failed: {error}");
                        }
                        p.forget_voice();
                        p.channel = None;
                        p.waiting_disconnect = false;
                        p.update_presence(&ctx, ".help for commands").await;
                    }
                }
                drop(p);
                send(&ctx, request.channel, e).await;
                continue;
            }
        };
        let title = track.title.clone();
        p.state.queue.push_back(track);
        if p.handle.is_some() {
            drop(p);
            send(&ctx, request.channel, format!("Queued **{title}**")).await;
        } else {
            p.waiting_disconnect = false;
            if p.channel.is_none() {
                p.channel = Some(request.channel);
            }
            let next = p.state.queue.pop_front().unwrap();
            start_track(&ctx, guild, &mut p, next, false, tx.clone()).await;
        }
    }
}

async fn fetch_changelog() -> Result<(u16, String), reqwest::Error> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    let client = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .expect("valid HTTP client configuration")
    });
    let response = client.get(CHANGELOG_URL).send().await?;
    let status = response.status().as_u16();
    let text = if status == 200 {
        response.text().await?
    } else {
        String::new()
    };
    Ok((status, text))
}

async fn check_updates(ctx: &Context, notifications: &Arc<Mutex<HashSet<ChannelId>>>) {
    log::info!("Checking GitHub for version updates...");
    let text = match fetch_changelog().await {
        Ok((200, text)) => text,
        Ok((status, _)) => {
            log::warn!("Could not check for updates: HTTP {status}");
            return;
        }
        Err(error) => {
            log::error!("Error checking for updates: {error}");
            return;
        }
    };
    let Some(latest) = commands::latest_version(&text) else {
        log::warn!("Could not parse version from GitHub changelog");
        return;
    };
    if !commands::newer(&latest, VERSION) {
        return;
    }
    let message = format!("🔄 **Meep Update Available!**\\n\\nCurrent version: **{VERSION}**\\nLatest version: **{latest}**\\n\\nPlease update your deployment (pull latest code and restart) to get the new version.");
    deliver_update(notifications, &message, |channel, message| async move {
        channel
            .say(&ctx.http, message)
            .await
            .map(|_| ())
            .map_err(|error| {
                log::warn!("Update notification failed for channel {channel}: {error}")
            })
    })
    .await;
}

async fn deliver_update<F, Delivery>(
    notifications: &Mutex<HashSet<ChannelId>>,
    message: &str,
    mut deliver: Delivery,
) where
    Delivery: FnMut(ChannelId, String) -> F,
    F: std::future::Future<Output = Result<(), ()>>,
{
    let channels: Vec<_> = notifications.lock().await.iter().copied().collect();
    for channel in channels {
        if deliver(channel, message.to_owned()).await.is_err() {
            notifications.lock().await.remove(&channel);
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn notifications_attempt_every_subscribed_id_without_a_guild_cache() {
    let thread = ChannelId::new(1);
    let direct_message = ChannelId::new(2);
    let deleted = ChannelId::new(3);
    let notifications = Mutex::new(HashSet::from([thread, direct_message, deleted]));
    let mut attempted = HashSet::new();
    deliver_update(&notifications, "Update available", |channel, message| {
        assert_eq!(message, "Update available");
        attempted.insert(channel);
        std::future::ready(if channel == deleted { Err(()) } else { Ok(()) })
    })
    .await;
    assert_eq!(attempted, HashSet::from([thread, direct_message, deleted]));
    assert_eq!(
        *notifications.lock().await,
        HashSet::from([thread, direct_message])
    );
}

async fn manual_update(ctx: &Context, channel: ChannelId) {
    send(ctx, channel, "🔍 Checking for updates...").await;
    match fetch_changelog().await {
        Err(e) => { log::error!("Error in manual update check: {e}"); send(ctx, channel, "❌ Error checking for updates. Please try again later.").await; },
        Ok((status, _)) if status != 200 => send(ctx, channel, format!("❌ Could not check for updates: HTTP {status}")).await,
        Ok((_, text)) => match commands::latest_version(&text) {
            None => send(ctx, channel, "❌ Could not parse version from changelog.").await,
            Some(latest) if commands::newer(&latest, VERSION) => send(ctx, channel, format!("🔄 **Update Available!**\\n\\nCurrent: **{VERSION}**\\nLatest: **{latest}**\\n\\nUpdate your bot (e.g., `git pull` + restart) to get the latest changes.")).await,
            Some(_) => send(ctx, channel, format!("✅ **Meep is up to date!**\\n\\nCurrent version: **{VERSION}**")).await,
        }
    }
}

async fn changelog(ctx: &Context, channel: ChannelId) {
    match fetch_changelog().await {
        Ok((200, text)) => send(ctx, channel, commands::format_changelog(&text)).await,
        _ => {
            send(
                ctx,
                channel,
                "❌ Could not fetch changelog from GitHub. Please try again later.",
            )
            .await
        }
    }
}

#[tokio::main]
async fn main() {
    use simplelog::{CombinedLogger, ConfigBuilder, LevelFilter, SharedLogger, WriteLogger};
    let log_config = ConfigBuilder::new().add_filter_allow_str("meep").build();
    let mut loggers: Vec<Box<dyn SharedLogger>> = vec![WriteLogger::new(
        LevelFilter::Info,
        log_config.clone(),
        std::io::stderr(),
    )];
    if let Ok(file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open("musicbot.log")
    {
        loggers.push(WriteLogger::new(LevelFilter::Info, log_config, file));
    }
    let _ = CombinedLogger::init(loggers);
    let _ = dotenvy::dotenv();
    let token = match env::var("DISCORD_TOKEN") {
        Ok(t) if !t.is_empty() => t,
        _ => {
            log::error!("DISCORD_TOKEN not found in environment variables.");
            log::error!("Please create a .env file with your Discord bot token:");
            log::error!("DISCORD_TOKEN=your_bot_token_here");
            std::process::exit(1);
        }
    };
    let shards = Arc::new(OnceLock::new());
    let handler = Bot {
        players: Arc::new(Mutex::new(HashMap::new())),
        notifications: Arc::new(Mutex::new(HashSet::new())),
        shard_manager: shards.clone(),
        updates_started: std::sync::atomic::AtomicBool::new(false),
    };
    let intents = GatewayIntents::non_privileged()
        | GatewayIntents::MESSAGE_CONTENT
        | GatewayIntents::GUILD_VOICE_STATES;
    log::info!("Starting Meep...");
    let client = Client::builder(token, intents)
        .event_handler(handler)
        .activity(ActivityData::listening("Meep starting..."))
        .status(OnlineStatus::Online)
        .register_songbird()
        .await;
    let mut client = match client {
        Ok(client) => client,
        Err(error) => {
            report_startup_error(error);
            return;
        }
    };
    let _ = shards.set(client.shard_manager.clone());
    if let Err(error) = client.start().await {
        report_startup_error(error);
    }
}

#[async_trait]
impl EventHandler for Bot {
    async fn guild_delete(
        &self,
        ctx: Context,
        incomplete: serenity::all::UnavailableGuild,
        _full: Option<serenity::all::Guild>,
    ) {
        if incomplete.unavailable {
            return;
        }
        let mut players = self.players.lock().await;
        if let Some((player, _)) = players.remove(&incomplete.id) {
            let mut player = player.lock().await;
            let manager = songbird::get(&ctx).await;
            let owned = player.call.clone().or_else(|| {
                if player.worker.is_some() {
                    manager
                        .as_ref()
                        .and_then(|manager| manager.get(incomplete.id))
                } else {
                    None
                }
            });
            player.cancel_session();
            if let (Some(manager), Some(owned)) = (manager, owned) {
                if manager
                    .get(incomplete.id)
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &owned))
                {
                    if let Err(e) = manager.remove(incomplete.id).await {
                        log::warn!("Guild voice cleanup failed: {e}");
                    }
                }
            }
            player.update_presence(&ctx, ".help for commands").await;
        }
    }

    async fn voice_state_update(
        &self,
        ctx: Context,
        old: Option<serenity::all::VoiceState>,
        new: serenity::all::VoiceState,
    ) {
        if new.user_id != ctx.cache.current_user().id || new.channel_id.is_some() {
            return;
        }
        let Some(guild) = new.guild_id else {
            return;
        };
        let old_voice = old
            .as_ref()
            .map(|voice| (voice.channel_id, voice.session_id.as_str()));
        let Some(session) = gateway_leave_session(old_voice, &new.session_id) else {
            return;
        };
        if bot_in_voice(&ctx, guild) {
            return;
        }
        let player = self
            .players
            .lock()
            .await
            .get(&guild)
            .map(|(p, _)| p.clone());
        if let Some(player) = player {
            let mut player = player.lock().await;
            let Some(manager) = songbird::get(&ctx).await else {
                return;
            };
            let (Some(owned), Some(channel)) = (player.call.as_ref(), player.voice_channel) else {
                return;
            };
            let event = VoiceDisconnect {
                epoch: player.epoch,
                revision: player.voice_revision,
                session: session.to_owned(),
                channel: old_voice
                    .and_then(|(channel, _)| channel)
                    .unwrap_or(channel),
                call: Arc::downgrade(owned),
                source: DisconnectSource::Gateway,
            };
            if !event.matches(&player, manager.get(guild).as_ref())
                || !event.requires_cleanup(bot_in_voice(&ctx, guild))
            {
                return;
            }
            if player.worker.is_some() {
                player.defer_disconnect(event);
                return;
            }
            close_voice(&mut player, &manager, guild).await;
            player.update_presence(&ctx, ".help for commands").await;
        }
    }

    async fn ready(&self, ctx: Context, _: Ready) {
        presence(&ctx, ".help for commands");
        log::info!("Meep is ready!");
        if !self
            .updates_started
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let notifications = self.notifications.clone();
            let periodic_ctx = ctx.clone();
            tokio::spawn(async move {
                let mut timer = tokio::time::interval(Duration::from_secs(6 * 3600));
                timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    timer.tick().await;
                    check_updates(&periodic_ctx, &notifications).await;
                }
            });
        }
        check_updates(&ctx, &self.notifications).await;
    }
    async fn message(&self, ctx: Context, msg: Message) {
        if msg.author.bot {
            return;
        }
        let Some(command) = commands::parse(&msg.content) else {
            return;
        };
        let channel = msg.channel_id;
        if let Some(guild) = msg.guild_id {
            let player = self
                .players
                .lock()
                .await
                .get(&guild)
                .map(|(player, _)| player.clone());
            if let Some(player) = player {
                let refusal = player.lock().await.command_refusal();
                if let Some(reply) = refusal {
                    send(&ctx, channel, reply).await;
                    return;
                }
            }
        }
        match command {
            Command::Error(e) => {
                send(&ctx, channel, e).await;
                return;
            }
            Command::Simple("help") => {
                send(&ctx, channel, commands::HELP).await;
                return;
            }
            Command::Simple("version") => {
                send(
                    &ctx,
                    channel,
                    format!("**Meep Version**\n\n**Version {VERSION} (Current)**"),
                )
                .await;
                return;
            }
            Command::Simple("ping") => {
                let latency = if let Some(manager) = self.shard_manager.get() {
                    manager
                        .runners
                        .lock()
                        .await
                        .get(&ctx.shard_id)
                        .and_then(|r| r.latency)
                        .map(|d| d.as_secs_f64() * 1000.0)
                        .unwrap_or(0.0)
                } else {
                    0.0
                };
                send(
                    &ctx,
                    channel,
                    format!("🏓 Pong! Latency: **{}ms**", latency.round()),
                )
                .await;
                return;
            }
            Command::Simple("updatenotify") => {
                self.notifications.lock().await.insert(channel);
                send(
                    &ctx,
                    channel,
                    "✅ Update notifications enabled for this channel.",
                )
                .await;
                return;
            }
            Command::Simple("noupdatenotify") => {
                self.notifications.lock().await.remove(&channel);
                send(
                    &ctx,
                    channel,
                    "❌ Update notifications disabled for this channel.",
                )
                .await;
                return;
            }
            Command::Simple("checkupdate") => {
                manual_update(&ctx, channel).await;
                return;
            }
            Command::Simple("changelog") => {
                changelog(&ctx, channel).await;
                return;
            }
            _ => (),
        }
        let Some(guild) = msg.guild_id else {
            send(&ctx, channel, playback_reply_in_dm(&command)).await;
            return;
        };
        let (player, tx) = self.player(guild, &ctx).await;
        let mut p = player.lock().await;
        // The worker may have started a join since the initial command check.
        if let Some(reply) = p.command_refusal() {
            drop(p);
            send(&ctx, channel, reply).await;
            return;
        }
        let manager = songbird::get(&ctx).await.expect("voice manager registered");
        match command {
            Command::Play(query) => {
                let voice = guild.to_guild_cached(&ctx.cache).and_then(|g| {
                    g.voice_states
                        .get(&msg.author.id)
                        .and_then(|v| v.channel_id)
                });
                let Some(voice) = voice else {
                    drop(p);
                    send(&ctx, channel, "❌ You must join a voice channel first.").await;
                    return;
                };
                if p.enqueue_play(query.to_owned(), voice, channel) {
                    let task = tokio::spawn(process_requests(
                        ctx.clone(),
                        guild,
                        Arc::downgrade(&player),
                        tx,
                    ));
                    p.worker = Some(task.abort_handle());
                }
            }
            Command::Volume(value) => {
                let reply = match &p.handle {
                    None => "❌ Nothing playing.".to_owned(),
                    Some(_) if !(0..=100).contains(&value) => {
                        "❌ Volume must be between 0 and 100.".to_owned()
                    }
                    Some(handle) => match handle.set_volume(value as f32 / 100.0) {
                        Ok(()) => format!("🔊 Volume set to {value}%"),
                        Err(error) => format!("⚠️ Error: {error}"),
                    },
                };
                drop(p);
                send(&ctx, channel, reply).await;
            }
            Command::Simple(name) => match name {
                "queue" => {
                    let q = &p.state.queue;
                    let reply = if q.is_empty() {
                        "❌ Queue is empty.".to_owned()
                    } else {
                        let lines = q
                            .iter()
                            .enumerate()
                            .map(|(i, t)| format!("{}. {}", i + 1, t.title))
                            .collect::<Vec<_>>()
                            .join("\n");
                        format!("📜 Queue:\n{lines}")
                    };
                    drop(p);
                    send(&ctx, channel, reply).await;
                }
                "clear" => {
                    p.state.queue.clear();
                    drop(p);
                    send(&ctx, channel, "🧹 Queue cleared.").await;
                }
                "loop" => {
                    p.state.looping = true;
                    drop(p);
                    send(&ctx, channel, "🔁 Loop enabled.").await;
                }
                "unloop" => {
                    p.state.looping = false;
                    drop(p);
                    send(&ctx, channel, "🔁 Loop disabled.").await;
                }
                "nowplaying" => {
                    let reply = p
                        .state
                        .current
                        .as_ref()
                        .filter(|_| p.handle.is_some() && !p.state.paused)
                        .map_or_else(
                            || "❌ Nothing playing.".to_owned(),
                            |track| format!("Now playing: **{}**", track.title),
                        );
                    drop(p);
                    send(&ctx, channel, reply).await;
                }
                "pause" => {
                    if let Some(h) = p.handle.as_ref().filter(|_| !p.state.paused) {
                        if let Err(e) = h.pause() {
                            drop(p);
                            send(&ctx, channel, format!("⚠️ Error: {e}")).await;
                            return;
                        }
                        p.state.paused = true;
                        presence(&ctx, "⏸ Paused");
                        drop(p);
                        send(&ctx, channel, "⏸ Paused.").await;
                    } else {
                        drop(p);
                        send(&ctx, channel, "❌ Nothing to pause.").await;
                    }
                }
                "resume" => {
                    if let Some(h) = p.handle.as_ref().filter(|_| p.state.paused) {
                        if let Err(e) = h.play() {
                            drop(p);
                            send(&ctx, channel, format!("⚠️ Error: {e}")).await;
                            return;
                        }
                        p.state.paused = false;
                        presence(
                            &ctx,
                            p.state
                                .current
                                .as_ref()
                                .map(|t| t.title.as_str())
                                .unwrap_or("Unknown"),
                        );
                        drop(p);
                        send(&ctx, channel, "▶️ Resumed.").await;
                    } else {
                        drop(p);
                        send(&ctx, channel, "❌ Nothing to resume.").await;
                    }
                }
                "stop" => {
                    p.cancel_session();
                    let has_call = manager.get(guild).is_some();
                    let connected = match manager.get(guild) {
                        Some(call) => call.lock().await.current_connection().is_some(),
                        None => false,
                    };
                    if has_call {
                        if let Err(e) = manager.remove(guild).await {
                            log::warn!("Voice disconnect failed: {e}");
                            drop(p);
                            send(&ctx, channel, format!("⚠️ Error: {e}")).await;
                            return;
                        }
                    }
                    if connected {
                        presence(&ctx, "Meep ready! .help for commands");
                        drop(p);
                        send(&ctx, channel, "⏹ Stopped and disconnected.").await;
                    } else {
                        drop(p);
                        send(&ctx, channel, "❌ Not in a voice channel.").await;
                    }
                }
                "skip" => {
                    if p.handle.is_none() || p.state.paused {
                        drop(p);
                        send(&ctx, channel, "Nothing playing!").await;
                    } else {
                        let generation = p.state.generation;
                        if let Some(h) = &p.handle {
                            if let Err(e) = h.stop() {
                                drop(p);
                                send(&ctx, channel, format!("⚠️ Error: {e}")).await;
                                return;
                            }
                        }
                        p.state.looping = false;
                        let pending = p.worker.is_some() || !p.requests.is_empty();
                        if p.state.queue.is_empty() && !pending {
                            p.cancel_session();
                            if let Err(error) = manager.remove(guild).await {
                                drop(p);
                                send(&ctx, channel, format!("⚠️ Error: {error}")).await;
                                return;
                            }
                            presence(&ctx, "Meep ready! .help for commands");
                            drop(p);
                            send(&ctx, channel, "⏹ Stopped and disconnected.").await;
                        } else {
                            advance(&ctx, guild, &mut p, generation, None, tx).await;
                            drop(p);
                            send(&ctx, channel, "Skipped track!").await;
                        }
                    }
                }
                _ => (),
            },
            _ => (),
        }
    }
}
