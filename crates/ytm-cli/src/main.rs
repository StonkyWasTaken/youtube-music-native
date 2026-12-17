//! Developer tool for trying the API client from a terminal.
//!
//! ytm search <query> [--songs|--albums|--artists|--videos|--playlists] [--more]
//! ytm suggest <text>
//! ytm album <MPREb_id> | playlist <id> [--all] | artist <UC_id> | home
//! ytm queue <videoId> [playlistId] [--more] | lyrics <videoId>
//! ytm stream <videoId> [--ytdlp] [--download] | play <file or videoId>
//! Options: --json, --api <base url>, --hl <lang>, --gl <region>
//! Sign-in: YTM_COOKIES="<Cookie header>" enables account requests.

use std::process::ExitCode;
use ytm_core::*;

struct Args {
    positional: Vec<String>,
    flags: Vec<String>,
    api: Option<String>,
    hl: Option<String>,
    gl: Option<String>,
}

fn parse_args() -> Args {
    let mut args = Args { positional: Vec::new(), flags: Vec::new(), api: None, hl: None, gl: None };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--api" => args.api = iter.next(),
            "--hl" => args.hl = iter.next(),
            "--gl" => args.gl = iter.next(),
            flag if flag.starts_with("--") => args.flags.push(flag.to_owned()),
            _ => args.positional.push(arg),
        }
    }
    args
}

fn duration(seconds: Option<u32>) -> String {
    seconds.map(|s| format!("{}:{:02}", s / 60, s % 60)).unwrap_or_else(|| "--:--".into())
}

fn print_track(index: usize, t: &Track) {
    let album = t.album.as_ref().map(|a| format!("  [{}]", a.name)).unwrap_or_default();
    let unavailable = if t.playable { "" } else { "  (unavailable)" };
    println!("{index:>3}. {}  {}  —  {}{album}  ({}){unavailable}", t.video_id, t.title, t.artist_names(), duration(t.duration));
}

fn print_item(index: usize, item: &Item) {
    match item {
        Item::Track(t) => print_track(index, t),
        Item::Album(a) => println!(
            "{index:>3}. album    {}  {}  —  {} {}",
            a.id,
            a.title,
            a.artists.iter().map(|x| x.name.as_str()).collect::<Vec<_>>().join(", "),
            a.year.as_deref().unwrap_or("")
        ),
        Item::Artist(a) => println!("{index:>3}. artist   {}  {}  {}", a.id, a.name, a.detail.as_deref().unwrap_or("")),
        Item::Playlist(p) => println!("{index:>3}. playlist {}  {}  —  {}", p.playlist_id(), p.title, p.author.as_deref().unwrap_or("")),
        Item::Other(o) => {
            println!("{index:>3}. {}  {}  {}", o.page_type.trim_start_matches("MUSIC_PAGE_TYPE_").to_lowercase(), o.id, o.title)
        }
    }
}

fn print_sections(sections: &[Section]) {
    for section in sections {
        println!("\n== {} {}", section.title, section.subtitle.as_deref().unwrap_or(""));
        for (i, item) in section.items.iter().enumerate() {
            print_item(i + 1, item);
        }
    }
}

macro_rules! output {
    ($json:expr, $value:expr, $text:block) => {
        if $json {
            println!("{}", serde_json::to_string_pretty(&$value).unwrap());
        } else $text
    };
}

async fn run(args: Args) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut builder = Client::builder();
    if let Some(api) = &args.api {
        builder = builder.api_base(api);
    }
    if let Some(hl) = &args.hl {
        builder = builder.language(hl);
    }
    if let Some(gl) = &args.gl {
        builder = builder.region(gl);
    }
    if let Ok(cookies) = std::env::var("YTM_COOKIES") {
        builder = builder.cookies(Cookies::parse(&cookies)?);
    }
    let client = builder.build()?;
    let json = args.flags.iter().any(|f| f == "--json");
    let flag = |name: &str| args.flags.iter().any(|f| f == name);
    let arg = |i: usize| args.positional.get(i).cloned().unwrap_or_default();
    match arg(0).as_str() {
        "search" => {
            let filter = [
                ("--songs", SearchFilter::Songs),
                ("--albums", SearchFilter::Albums),
                ("--artists", SearchFilter::Artists),
                ("--videos", SearchFilter::Videos),
                ("--playlists", SearchFilter::CommunityPlaylists),
            ]
            .into_iter()
            .find(|(f, _)| flag(f))
            .map(|(_, v)| v);
            let mut results = client.search(&args.positional[1..].join(" "), filter).await?;
            if flag("--more") {
                if let Some(token) = results.continuation.clone() {
                    let more = client.search_more(&token).await?;
                    results.items.extend(more.items);
                    results.continuation = more.continuation;
                }
            }
            output!(json, results, {
                if let Some(top) = &results.top_result {
                    print!("top: ");
                    print_item(0, top);
                }
                for (i, item) in results.items.iter().enumerate() {
                    print_item(i + 1, item);
                }
                println!("({} items, more: {})", results.items.len(), results.continuation.is_some());
            });
        }
        "suggest" => {
            let s = client.suggestions(&args.positional[1..].join(" ")).await?;
            output!(json, s, {
                s.queries.iter().for_each(|q| println!("  {q}"));
                s.items.iter().enumerate().for_each(|(i, item)| print_item(i + 1, item));
            });
        }
        "album" => {
            let album = client.album(&arg(1)).await?;
            output!(json, album, {
                println!(
                    "{} — {} ({} {})  {}",
                    album.title,
                    album.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "),
                    album.kind.as_deref().unwrap_or(""),
                    album.year.as_deref().unwrap_or(""),
                    album.summary.as_deref().unwrap_or("")
                );
                album.tracks.iter().enumerate().for_each(|(i, t)| print_track(i + 1, t));
            });
        }
        "playlist" => {
            let mut playlist = client.playlist(&arg(1)).await?;
            while flag("--all") {
                let Some(token) = playlist.continuation.take() else { break };
                let (more, next) = client.playlist_more(&token).await?;
                if more.is_empty() {
                    break;
                }
                playlist.tracks.extend(more);
                playlist.continuation = next;
            }
            output!(json, playlist, {
                println!(
                    "{} — {}  {}",
                    playlist.title,
                    playlist.author.as_deref().unwrap_or(""),
                    playlist.summary.as_deref().unwrap_or("")
                );
                playlist.tracks.iter().enumerate().for_each(|(i, t)| print_track(i + 1, t));
                println!("({} tracks, more: {})", playlist.tracks.len(), playlist.continuation.is_some());
            });
        }
        "artist" => {
            let artist = client.artist(&arg(1)).await?;
            output!(json, artist, {
                println!(
                    "{}  {}  {}",
                    artist.name,
                    artist.subscribers.as_deref().unwrap_or(""),
                    artist.monthly_audience.as_deref().unwrap_or("")
                );
                println!("\n== Top songs");
                artist.top_songs.iter().enumerate().for_each(|(i, t)| print_track(i + 1, t));
                print_sections(&artist.sections);
            });
        }
        "home" => {
            let home = client.home().await?;
            output!(json, home, { print_sections(&home.sections) });
        }
        "queue" => {
            let playlist = args.positional.get(2).map(String::as_str);
            let mut queue = client.queue(&arg(1), playlist).await?;
            if flag("--more") {
                if let (Some(token), Some(id)) = (queue.continuation.clone(), queue.playlist_id.clone()) {
                    let (more, next) = client.queue_more(&token, &id).await?;
                    queue.tracks.extend(more);
                    queue.continuation = next;
                }
            }
            output!(json, queue, {
                queue.tracks.iter().enumerate().for_each(|(i, t)| print_track(i + 1, t));
                println!(
                    "({} tracks, current {:?}, lyrics {:?}, more: {})",
                    queue.tracks.len(),
                    queue.current,
                    queue.lyrics_id,
                    queue.continuation.is_some()
                );
            });
        }
        "lyrics" => {
            let queue = client.queue(&arg(1), None).await?;
            let lyrics = match &queue.lyrics_id {
                Some(id) => client.lyrics(id).await?,
                None => None,
            };
            output!(json, lyrics, {
                match &lyrics {
                    Some(l) => println!("{}\n\n{}", l.text, l.source.as_deref().unwrap_or("")),
                    None => println!("No lyrics for this song."),
                }
            });
        }
        "stream" => {
            let dirs = std::env::temp_dir().join("ytm-cli");
            let streams =
                std::sync::Arc::new(ytm_stream::Streams::new(dirs.join("tools"), ytm_stream::Cache::new(dirs.join("cache"), 1 << 30))?);
            let id = arg(1);
            let started = std::time::Instant::now();
            let info = if flag("--ytdlp") {
                ytm_stream::Tools::new(dirs.join("tools"), Default::default()).resolve(&id, None).await?
            } else {
                streams.resolve(&id).await?
            };
            let best = info.best().ok_or("no AAC format")?;
            println!(
                "{} in {:.2}s: itag {} {} {} kbps, {:?} bytes, gain {:.1} dB, duration {:?}",
                info.source,
                started.elapsed().as_secs_f64(),
                best.itag,
                best.mime,
                best.bitrate / 1000,
                best.content_length,
                info.normalization_gain_db(),
                info.duration
            );
            if flag("--download") {
                let fetched = streams.fetch(&id, |done, total| eprint!("\r{done}/{total}")).await?;
                println!("\nsaved {}", fetched.path.display());
                if flag("--decode") {
                    // Decode the whole file to prove it is playable audio.
                    let mut decoder = ytm_audio::Decoder::open(ytm_audio::Source::File(fetched.path), 48_000)?;
                    let mut buffer = vec![0f32; 48_000 * 2];
                    let mut frames = 0usize;
                    loop {
                        let n = decoder.read(&mut buffer);
                        if n == 0 {
                            break;
                        }
                        frames += n / 2;
                    }
                    let seconds = frames as f64 / 48_000.0;
                    println!("decoded {seconds:.1}s of audio");
                    if seconds < 10.0 {
                        return Err("the downloaded file is not playable".into());
                    }
                }
            }
        }
        "play" => {
            let target = arg(1);
            let (path, gain_db, duration) = if std::path::Path::new(&target).exists() {
                (std::path::PathBuf::from(&target), 0.0, None)
            } else {
                let dirs = std::env::temp_dir().join("ytm-cli");
                let streams =
                    std::sync::Arc::new(ytm_stream::Streams::new(dirs.join("tools"), ytm_stream::Cache::new(dirs.join("cache"), 1 << 30))?);
                let f = streams.fetch(&target, |_, _| {}).await?;
                (f.path, f.gain_db, f.duration)
            };
            let (player, events) = ytm_audio::Player::start(ytm_audio::Settings::default());
            let mut request = ytm_audio::TrackRequest::new(1, ytm_audio::Source::File(path));
            request.gain_db = gain_db;
            request.duration = duration;
            player.load(request, false);
            for event in events {
                match event {
                    ytm_audio::Event::Position { position, duration, .. } => {
                        eprint!("\r{position:6.1} / {:6.1}", duration.unwrap_or(0.0))
                    }
                    ytm_audio::Event::Ended { .. } => break,
                    ytm_audio::Event::Error { message, .. } => return Err(message.into()),
                    _ => {}
                }
            }
            eprintln!();
        }
        "liked" => {
            let liked = client.liked_songs().await?;
            output!(json, liked, { liked.tracks.iter().enumerate().for_each(|(i, t)| print_track(i + 1, t)) });
        }
        _ => {
            eprintln!(
                "{}",
                include_str!("main.rs").lines().skip(2).take(6).map(|l| l.trim_start_matches("//! ")).collect::<Vec<_>>().join("\n")
            );
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(parse_args()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
