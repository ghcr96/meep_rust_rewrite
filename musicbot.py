# discord_music_bot.py

import os
import asyncio
import logging
import re
from dataclasses import dataclass, field
from typing import Optional

import aiohttp
import discord
from discord.ext import commands, tasks
from dotenv import load_dotenv
from yt_dlp import YoutubeDL, DownloadError
from discord import PCMVolumeTransformer

# Configure logging
logging.basicConfig(
    level=logging.INFO,
    format='%(asctime)s - %(name)s - %(levelname)s - %(message)s',
    handlers=[
        logging.FileHandler('musicbot.log'),
        logging.StreamHandler()
    ]
)
logger = logging.getLogger(__name__)

# ─── Configuration ────────────────────────────────────────────────────────────────
load_dotenv()
TOKEN = os.getenv("DISCORD_TOKEN")
CURRENT_VERSION = "1.5.1"
GITHUB_CHANGELOG_URL = "https://raw.githubusercontent.com/ghcr96/musicbot/main/CHANGELOG.md"

if not TOKEN:
    logger.error("DISCORD_TOKEN not found in environment variables.")
    logger.error("Please create a .env file with your Discord bot token:")
    logger.error("DISCORD_TOKEN=your_bot_token_here")
    exit(1)

YTDL_OPTIONS = {
    "format": "bestaudio/best",
    "noplaylist": True,
    "default_search": "ytsearch",
    "quiet": True,
}
FFMPEG_OPTIONS = {
    "before_options": "-reconnect 1 -reconnect_streamed 1 -reconnect_delay_max 5",
    "options": "-vn",
}

# Explicit FFmpeg executable path (fall back to PATH if not provided)
FFMPEG_EXECUTABLE = os.getenv("FFMPEG_EXECUTABLE", "ffmpeg")

# Enable required intents for voice functionality
intents = discord.Intents.default()
intents.message_content = True
intents.voice_states = True
intents.guilds = True

ytdl = YoutubeDL(YTDL_OPTIONS)


@dataclass
class Track:
    url: str
    title: str
    thumbnail: Optional[str] = None


@dataclass
class GuildState:
    queue: list[Track] = field(default_factory=list)
    loop: bool = False
    current: Optional[Track] = None


# ─── Music Cog ──────────────────────────────────────────────────────────────────
class Music(commands.Cog):
    """Music playback commands."""

    def __init__(self, bot: commands.Bot):
        self.bot = bot
        self.guild_state: dict[int, GuildState] = {}
        self.update_check_channels: set[int] = set()  # Channels to notify about updates
        self.version_check_task.start()  # Start version checking task

    def _get_state(self, guild_id: int) -> GuildState:
        return self.guild_state.setdefault(guild_id, GuildState())

    @staticmethod
    def _extract_thumbnail(info: dict) -> Optional[str]:
        """Pick the highest-resolution thumbnail available from yt_dlp info."""
        if thumb := info.get("thumbnail"):
            return thumb
        thumbs = info.get("thumbnails") or []
        if not thumbs:
            return None
        # Prefer highest resolution thumbnail
        best = max(thumbs, key=lambda t: t.get("height", 0) * t.get("width", 0))
        return best.get("url")

    async def _ensure_voice(self, ctx) -> Optional[discord.VoiceClient]:
        """Ensure the bot is connected to the caller's voice channel."""
        if not ctx.author.voice:
            await ctx.send("❌ You must join a voice channel first.")
            return None

        channel = ctx.author.voice.channel
        try:
            if ctx.voice_client:
                vc = ctx.voice_client
                if vc.channel != channel:
                    await vc.move_to(channel)
            else:
                logger.info(f"Connecting to voice channel: {channel.name}")
                vc = await channel.connect(timeout=10.0, reconnect=True)
                logger.info(f"Successfully connected to voice channel: {channel.name}")
            return vc
        except asyncio.TimeoutError:
            logger.error("Voice connection timed out")
            await ctx.send("❌ Connection to voice channel timed out. Please try again.")
        except discord.ClientException as e:
            logger.error(f"Discord client error during voice connection: {e}")
            await ctx.send(f"❌ Failed to connect to voice channel: {e}")
        except Exception as e:
            logger.error(f"Unexpected error during voice connection: {e}")
            await ctx.send(f"❌ Voice connection failed: {e}")
        return None

    async def update_status(self, activity_type, name):
        """Update bot status dynamically."""
        await self.bot.change_presence(
            activity=discord.Activity(type=activity_type, name=name)
        )

    @commands.Cog.listener()
    async def on_ready(self):
        if not discord.opus.is_loaded():
            try:
                discord.opus.load_opus("/opt/homebrew/lib/libopus.0.dylib")
                logger.info("Opus library loaded successfully.")
            except OSError:
                logger.warning("Opus library not found at macOS path; trying Linux path...")
        if not discord.opus.is_loaded():
            try:
                discord.opus.load_opus("/usr/lib/x86_64-linux-gnu/libopus.so.0")
                logger.info("Opus library loaded successfully.")
            except OSError:
                logger.warning("Opus library not found; voice will be disabled.")

        await self.update_status(discord.ActivityType.playing, ".help for commands")
        logger.info("Meep is ready!")
        
        # Check for updates on startup
        await self.check_for_updates()


    @commands.Cog.listener()
    async def on_command_error(self, ctx, error):
        if isinstance(error, commands.CommandNotFound):
            await ctx.send("❌ Unknown command. Try `.help`.")
        elif isinstance(error, commands.MissingRequiredArgument):
            await ctx.send(f"❌ Missing argument: `{error.param.name}`.")
        else:
            await ctx.send(f"⚠️ Error: {error}")

    @commands.command(help="Search YouTube and play the top result")
    async def play(self, ctx, *, query: str):
        guild_id = ctx.guild.id
        state = self._get_state(guild_id)

        vc = await self._ensure_voice(ctx)
        if not vc:
            return

        # Fetch info
        try:
            info = ytdl.extract_info(query, download=False)
        except DownloadError as e:
            return await ctx.send(f"❌ Could not fetch audio: {e}")

        if "entries" in info:
            info = info["entries"][0]

        # Pick best audio-only stream
        formats = [f for f in info.get("formats", [])
                   if f.get("acodec") != "none" and f.get("vcodec") == "none"]
        if not formats:
            return await ctx.send("❌ No playable audio format found.")

        best = max(formats, key=lambda f: f.get("abr") or 0)
        url, title = best["url"], info.get("title", "Unknown")

        track = Track(
            url=url,
            title=title,
            thumbnail=self._extract_thumbnail(info)
        )

        # Enqueue track; if nothing is playing, start immediately
        state.queue.append(track)

        if vc.is_playing() or vc.is_paused():
            return await ctx.send(f"Queued **{title}**")

        next_track = state.queue.pop(0)
        await self._start_playback(ctx, state, guild_id, vc, next_track)

    async def _start_playback(self, ctx, state: GuildState, guild_id: int, vc, track: Track, looped: bool = False):
        """Start playback for a given track and wire up completion handler."""
        state.current = track
        try:
            logger.info(f"Creating audio source for: {track.title}")
            source = PCMVolumeTransformer(
                discord.FFmpegPCMAudio(track.url, executable=FFMPEG_EXECUTABLE, **FFMPEG_OPTIONS)
            )
        except Exception as e:
            logger.error(f"Failed to create audio source: {e}")
            return await ctx.send(f"❌ Failed to create audio source: {e}")

        def _after(err):
            asyncio.run_coroutine_threadsafe(
                self._handle_after(ctx, state, guild_id, vc, err),
                self.bot.loop
            )

        vc.play(source, after=_after)
        status_title = f"🔁 {track.title}" if looped else track.title
        await self.update_status(discord.ActivityType.playing, status_title)
        message_prefix = "🔁 Looping" if looped else "Now playing"
        if track.thumbnail:
            embed = discord.Embed(description=f"{message_prefix} **{track.title}**")
            embed.set_image(url=track.thumbnail)
            await ctx.send(embed=embed)
        else:
            await ctx.send(f"{message_prefix} **{track.title}**")
        logger.info(f"Started playing: {track.title}")

    async def _handle_after(self, ctx, state: GuildState, guild_id, vc, err):
        """Handle end-of-track behavior, including looping and queue advancement."""
        if err:
            logger.error(f"Audio playback error: {err}")
            await ctx.channel.send(f"❌ Audio playback error: {err}")
            # attempt to move on if possible
        queue = state.queue

        if state.loop and state.current:
            return await self._start_playback(ctx, state, guild_id, vc, state.current, looped=True)

        if queue:
            next_track = queue.pop(0)
            return await self._start_playback(ctx, state, guild_id, vc, next_track)

        # Nothing left to play
        state.current = None
        await self.update_status(discord.ActivityType.playing, ".help for commands")
        await vc.disconnect()

    @commands.command(help="Skips the track")
    async def skip(self, ctx):
        vc = ctx.voice_client
        if not vc or not vc.is_playing():
            return await ctx.send("Nothing playing!")

        guild_id = ctx.guild.id
        state = self._get_state(guild_id)
        state.loop = False

        no_next_track = not state.queue
        if no_next_track:
            state.queue.clear()
            state.current = None
            state.loop = False
            await vc.disconnect()
            # Reset status to default
            await self.update_status(discord.ActivityType.playing, "Meep ready! .help for commands")
            return await ctx.send("⏹ Stopped and disconnected.")

        vc.stop()
        await ctx.send("Skipped track!")
        

    @commands.command(help="Stop and leave")
    async def stop(self, ctx):
        vc = ctx.voice_client
        if vc:
            state = self._get_state(ctx.guild.id)
            state.queue.clear()
            state.current = None
            state.loop = False
            await vc.disconnect()
            # Reset status to default
            await self.update_status(discord.ActivityType.playing, "Meep ready! .help for commands")
            await ctx.send("⏹ Stopped and disconnected.")
        else:
            await ctx.send("❌ Not in a voice channel.")

    @commands.command(help="Pause playback")
    async def pause(self, ctx):
        vc = ctx.voice_client
        if vc and vc.is_playing():
            vc.pause()
            # Update status to show paused
            await self.update_status(discord.ActivityType.playing, "⏸ Paused")
            await ctx.send("⏸ Paused.")
        else:
            await ctx.send("❌ Nothing to pause.")

    @commands.command(help="Resume playback")
    async def resume(self, ctx):
        vc = ctx.voice_client
        if vc and vc.is_paused():
            vc.resume()
            # Get current song title for status
            current = self._get_state(ctx.guild.id).current
            current_title = current.title if current else "Unknown"
            await self.update_status(discord.ActivityType.playing, f"{current_title}")
            await ctx.send("▶️ Resumed.")
        else:
            await ctx.send("❌ Nothing to resume.")

    @commands.command(help="Set volume (0–100)")
    async def volume(self, ctx, vol: int):
        vc = ctx.voice_client
        if not vc or not getattr(vc, "source", None):
            return await ctx.send("❌ Nothing playing.")
        if 0 <= vol <= 100:
            vc.source.volume = vol / 100
            await ctx.send(f"🔊 Volume set to {vol}%")
        else:
            await ctx.send("❌ Volume must be between 0 and 100.")

    @commands.command(help="Show queue")
    async def queue(self, ctx):
        q = self._get_state(ctx.guild.id).queue
        if not q:
            return await ctx.send("❌ Queue is empty.")
        lines = [f"{i+1}. {item.title}" for i, item in enumerate(q)]
        await ctx.send("📜 Queue:\n" + "\n".join(lines))

    @commands.command(help="Clear the queue")
    async def clear(self, ctx):
        self._get_state(ctx.guild.id).queue.clear()
        await ctx.send("🧹 Queue cleared.")

    @commands.command(help="Enable loop")
    async def loop(self, ctx):
        self._get_state(ctx.guild.id).loop = True
        await ctx.send("🔁 Loop enabled.")

    @commands.command(help="Disable loop")
    async def unloop(self, ctx):
        self._get_state(ctx.guild.id).loop = False
        await ctx.send("🔁 Loop disabled.")

    @commands.command(help="Show current track")
    async def nowplaying(self, ctx):
        vc = ctx.voice_client
        current = self._get_state(ctx.guild.id).current
        if vc and vc.is_playing() and current:
            await ctx.send(f"Now playing: **{current.title}**")
        else:
            await ctx.send("❌ Nothing playing.")
    
    @tasks.loop(hours=6)  # Check for updates every 6 hours
    async def version_check_task(self):
        """Periodic version check task - only notifies if out of date"""
        await self.check_for_updates()
    
    @version_check_task.before_loop
    async def before_version_check(self):
        """Wait until bot is ready before starting version checks"""
        await self.bot.wait_until_ready()
    
    async def check_for_updates(self):
        """Check GitHub for newer version and notify only if out of date"""
        logger.info("Checking GitHub for version updates...")
        try:
            async with aiohttp.ClientSession() as session:
                latest_version, status = await self._fetch_latest_version(session)
                if status != 200:
                    logger.warning(f"Could not check for updates: HTTP {status}")
                    return

                if latest_version:
                    logger.info(f"Parsed latest version from GitHub: {latest_version} (current: {CURRENT_VERSION})")
                    if self.is_newer_version(latest_version, CURRENT_VERSION):
                        logger.info(f"New version {latest_version} available - sending notifications")
                        await self.notify_update_available(latest_version)
                    else:
                        logger.info("Meep is up to date")
                else:
                    logger.warning("Could not parse version from GitHub changelog")
        except Exception as e:
            logger.error(f"Error checking for updates: {e}")
    
    def parse_latest_version(self, changelog_content: str) -> str:
        """Parse the latest version from changelog content"""
        # Look for first version pattern like ## [1.3.0]
        match = re.search(r'## \[([0-9]+\.[0-9]+\.[0-9]+)\]', changelog_content)
        return match.group(1) if match else None
    
    def is_newer_version(self, latest: str, current: str) -> bool:
        """Compare version strings (semantic versioning)"""
        latest_parts = [int(x) for x in latest.split('.')]
        current_parts = [int(x) for x in current.split('.')]
        
        # Pad shorter version with zeros
        while len(latest_parts) < 3:
            latest_parts.append(0)
        while len(current_parts) < 3:
            current_parts.append(0)
        
        return latest_parts > current_parts
    
    async def _fetch_latest_version(self, session: aiohttp.ClientSession) -> tuple[Optional[str], int]:
        """Fetch latest version string and status code from changelog source."""
        async with session.get(GITHUB_CHANGELOG_URL) as response:
            status = response.status
            logger.info(f"GitHub version check response: HTTP {status}")
            if status == 200:
                changelog_content = await response.text()
                return self.parse_latest_version(changelog_content), status
            return None, status
    
    async def notify_update_available(self, latest_version: str):
        """Notify registered channels about available update (only when out of date)"""
        if not self.update_check_channels:
            logger.info("No channels registered for update notifications")
            return
        
        logger.info(f"Sending update notifications to {len(self.update_check_channels)} channels")
        update_message = f"🔄 **Meep Update Available!**\\n\\n" \
                        f"Current version: **{CURRENT_VERSION}**\\n" \
                        f"Latest version: **{latest_version}**\\n\\n" \
                        f"Please update your deployment (pull latest code and restart) to get the new version."
        
        for channel_id in self.update_check_channels.copy():
            try:
                channel = self.bot.get_channel(channel_id)
                if channel:
                    await channel.send(update_message)
                    logger.info(f"Update notification sent to channel {channel_id} ({channel.name})")
                else:
                    logger.warning(f"Could not find channel {channel_id}, removing from notifications")
                    self.update_check_channels.discard(channel_id)
            except Exception as e:
                logger.error(f"Error sending update notification to channel {channel_id}: {e}")
                self.update_check_channels.discard(channel_id)
    
    @commands.command(help="Enable update notifications in this channel")
    async def updatenotify(self, ctx):
        """Enable update notifications for this channel"""
        self.update_check_channels.add(ctx.channel.id)
        await ctx.send("✅ Update notifications enabled for this channel.")
        logger.info(f"Update notifications enabled for channel {ctx.channel.id} ({ctx.channel.name})")
    
    @commands.command(help="Disable update notifications in this channel")
    async def noupdatenotify(self, ctx):
        """Disable update notifications for this channel"""
        self.update_check_channels.discard(ctx.channel.id)
        await ctx.send("❌ Update notifications disabled for this channel.")
        logger.info(f"Update notifications disabled for channel {ctx.channel.id} ({ctx.channel.name})")
    
    @commands.command(help="Manually check for updates")
    async def checkupdate(self, ctx):
        """Manually check for updates"""
        await ctx.send("🔍 Checking for updates...")
        logger.info(f"Manual update check requested by {ctx.author} in {ctx.channel}")
        
        try:
            async with aiohttp.ClientSession() as session:
                latest_version, status = await self._fetch_latest_version(session)
                if status != 200:
                    return await ctx.send(f"❌ Could not check for updates: HTTP {status}")

                if latest_version:
                    logger.info(f"Manual check - parsed version: {latest_version} (current: {CURRENT_VERSION})")
                    if self.is_newer_version(latest_version, CURRENT_VERSION):
                        await ctx.send(f"🔄 **Update Available!**\\n\\n" \
                                     f"Current: **{CURRENT_VERSION}**\\n" \
                                     f"Latest: **{latest_version}**\\n\\n" \
                                     f"Update your bot (e.g., `git pull` + restart) to get the latest changes.")
                    else:
                        await ctx.send(f"✅ **Meep is up to date!**\\n\\n" \
                                     f"Current version: **{CURRENT_VERSION}**")
                else:
                    logger.warning("Manual check - could not parse version from changelog")
                    await ctx.send("❌ Could not parse version from changelog.")
        except Exception as e:
            logger.error(f"Error in manual update check: {e}")
            await ctx.send("❌ Error checking for updates. Please try again later.")
    @commands.command(help="Provides a list of commands")
    async def help(self, ctx):
        help_text = """**Meep Commands**

**Playback:**
• `.play <query>` - Search YouTube and play the top result
• `.skip` - Skip the current track
• `.stop` - Stop and leave voice channel
• `.pause` - Pause playback
• `.resume` - Resume playback

**Queue Management:**
• `.queue` - Show current queue
• `.clear` - Clear the queue
• `.nowplaying` - Show current track

**Settings:**
• `.volume <0-100>` - Set volume
• `.loop` - Enable loop (repeat current song)
• `.unloop` - Disable loop

**Utility:**
• `.ping` - Check bot responsiveness
• `.changelog` - Show bot version history
• `.version` - Show bot's version"""
        
        await ctx.send(help_text)



# ─── General Cog ────────────────────────────────────────────────────────────────
class General(commands.Cog):
    """Utility commands."""

    def __init__(self, bot: commands.Bot):
        self.bot = bot

    @commands.command(help="Check bot responsiveness")
    async def ping(self, ctx):
        latency = round(self.bot.latency * 1000)  # Convert to milliseconds
        await ctx.send(f"🏓 Pong! Latency: **{latency}ms**")

    @commands.command(help="Show bot changelog")
    async def changelog(self, ctx):
        # GitHub raw URL for the CHANGELOG.md file
        github_url = GITHUB_CHANGELOG_URL
        
        try:
            async with aiohttp.ClientSession() as session:
                async with session.get(github_url) as response:
                    if response.status == 200:
                        changelog_content = await response.text()
                        
                        # Format the markdown for Discord
                        # Remove the main title and format for Discord display
                        lines = changelog_content.split('\n')
                        formatted_lines = []
                        
                        for line in lines[2:]:  # Skip the main title
                            if line.startswith('## ['):
                                # Version headers
                                formatted_lines.append(f"**{line[3:].strip()}**")
                            elif line.startswith('### '):
                                # Section headers
                                formatted_lines.append(f"\n**{line[4:].strip()}**")
                            elif line.startswith('- **'):
                                # Feature items
                                formatted_lines.append(f"• {line[2:].strip()}")
                            elif line.strip() and not line.startswith('#'):
                                # Regular content
                                formatted_lines.append(line)
                        
                        # Limit to first 1900 characters for Discord message limit
                        changelog_text = '\n'.join(formatted_lines)[:1900]
                        if len('\n'.join(formatted_lines)) > 1900:
                            changelog_text += "\n\n*...view full changelog on GitHub*"
                        
                        await ctx.send(f"**Meep Changelog**\n\n{changelog_text}")
                    else:
                        raise aiohttp.ClientResponseError(None, None, status=response.status)
                        
        except Exception as e:
            logger.error(f"Error fetching changelog: {e}")
            await ctx.send("❌ Could not fetch changelog from GitHub. Please try again later.")
            
    @commands.command(help="Show bot version")
    async def version(self, ctx):
        version_text = """**Meep Version**

**Version 1.5.1 (Current)**"""
        
        await ctx.send(version_text)


# ─── Bot Subclass ──────────────────────────────────────────────────────────────
class MusicBot(commands.Bot):
    def __init__(self):
        super().__init__(
            command_prefix=".",
            intents=intents,
            help_command=None,
            status=discord.Status.online,
            activity=discord.Activity(type=discord.ActivityType.listening, name="Meep starting...")
        )

    async def setup_hook(self):
        await self.add_cog(Music(self))
        await self.add_cog(General(self))


# ─── Entry Point ───────────────────────────────────────────────────────────────
if __name__ == "__main__":
    bot = MusicBot()
    try:
        logger.info("Starting Meep...")
        bot.run(TOKEN)
    except discord.LoginFailure:
        logger.error("Invalid Discord token. Please check your .env file.")
    except KeyboardInterrupt:
        logger.info("Bot shutdown requested by user.")
    except Exception as e:
        logger.error(f"Unexpected error: {e}")
        logger.error("Please check your configuration and try again.")
