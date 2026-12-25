//! cargo run -p bevy_duckpanel --example screenshot --features screenshot
//! A system error captures a static scene and uploads a JPEG to a loopback receiver.
//! DuckpanelMask marks the secret label and orange sprite. Text inputs are masked automatically.
//! The proof checks that those three regions are black and the safe label and cyan sprite stay bright.
//! Approximate main-thread timings span First to Last, excluding rendering and vsync.
use bevy::{
    image::{CompressedImageFormats, ImageType},
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
    text::EditableText,
    ui_widgets::TextInput,
};
use bevy_duckpanel::{Duckpanel, DuckpanelMask, DuckpanelPlugin};
use duckpanel::Options;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

const FAIL_FRAME: usize = 60;
const EXPECTED_RECTS: usize = 5;
const BLACK_THRESHOLD: u8 = 24;
const INSET: f32 = 4.;
const JPEG: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/screenshot-proof.jpg"
);

fn reply(batch: Value) -> Value {
    let mut tokens = vec![];
    for event in batch["events"].as_array().into_iter().flatten() {
        if event["event"] == "$error"
            && let Some(files) = event["props"]["$attachments"].as_array()
        {
            for file in files.iter().filter(|f| f["kind"] == "screenshot") {
                tokens.push(json!({"id":file["id"],"token":"t"}));
            }
        }
    }
    if tokens.is_empty() {
        return json!({});
    }
    json!({"attachments":tokens})
}

fn serve(listener: TcpListener, tx: mpsc::Sender<Vec<u8>>) {
    for socket in listener.incoming() {
        if let Err(error) = receive(socket, &tx) {
            eprintln!("Loopback receiver: {error}");
        }
    }
}

fn receive(socket: std::io::Result<std::net::TcpStream>, tx: &mpsc::Sender<Vec<u8>>) -> Result {
    let mut socket = socket?;
    let timeout = Some(Duration::from_secs(2));
    socket.set_read_timeout(timeout)?;
    socket.set_write_timeout(timeout)?;
    let mut reader = BufReader::new(&socket);
    let mut lines = reader.by_ref().lines();
    let Some(Ok(request)) = lines.next() else {
        return Ok(());
    };
    let mut length = 0;
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse::<usize>()?;
        }
    }
    let mut bytes = Vec::new();
    reader.take(length as u64).read_to_end(&mut bytes)?;
    if bytes.len() != length {
        return Err("incomplete request".into());
    }
    let upload = request.starts_with("PUT /v1/attachments/");
    let mut body = "{}".to_owned();
    if upload {
        std::fs::write(JPEG, &bytes)?;
    } else if request.starts_with("POST /v1/batch?") {
        let batch = if bytes.starts_with(&[0x1f, 0x8b]) {
            serde_json::from_reader(flate2::read::GzDecoder::new(&bytes[..]))?
        } else {
            serde_json::from_slice(&bytes)?
        };
        body = reply(batch).to_string();
    }
    let len = body.len();
    let headers = format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {len}");
    write!(socket, "{headers}\r\n\r\n{body}")?;
    if upload {
        let _ = tx.send(bytes);
    }
    Ok(())
}

/// Region label and whether its pixels should be masked.
#[derive(Component, Copy, Clone)]
struct Check(&'static str, bool);

fn scene(mut commands: Commands) {
    commands.spawn(Camera2d);
    let panel = |top, color, name, masked| {
        (
            Node {
                position_type: PositionType::Absolute,
                left: px(60),
                top: px(top),
                width: px(260),
                height: px(50),
                ..default()
            },
            BackgroundColor(color),
            Check(name, masked),
        )
    };
    let secret = panel(40, Color::srgb(1., 0.3, 0.4), "secret", true);
    let safe = panel(115, Color::srgb(0., 0.8, 0.5), "SAFE LABEL", false);
    let field = panel(190, Color::srgb(0.6, 0.4, 1.), "input", true);
    let text = Text::new("SECRET 4111 1111");
    commands.spawn((secret, DuckpanelMask, children![text]));
    commands.spawn((safe, children![Text::new("SAFE LABEL")]));
    let mut input = EditableText::default();
    input.editor.set_text("Private input");
    commands.spawn((field, TextInput, input));
    let square = |x, color| {
        (
            Sprite::from_color(color, Vec2::splat(120.)),
            Transform::from_xyz(x, -120., 0.),
        )
    };
    let orange = square(-160., Color::srgb(1., 0.6, 0.));
    let cyan = square(160., Color::srgb(0., 1., 1.));
    commands.spawn((orange, Check("masked sprite", true), DuckpanelMask));
    commands.spawn((cyan, Check("safe sprite", false)));
}

#[derive(Resource, Default)]
struct Proof {
    start: Option<Instant>,
    fired: Option<Instant>,
    frames: Vec<f64>,
    wanted: bool,
    request: Option<usize>,
    arrival: Option<usize>,
}

fn fail(mut proof: ResMut<Proof>) -> Result {
    if proof.frames.len() == FAIL_FRAME {
        proof.fired = Some(Instant::now());
        return Err(BevyError::error("screenshot proof"));
    }
    Ok(())
}

fn measure(mut proof: ResMut<Proof>, dp: Res<Duckpanel>, shots: Query<(), Added<Screenshot>>) {
    // A screenshot spawned in PostUpdate also catches requests between samples.
    let wanted = dp.screenshot_wanted();
    if proof.request.is_none() && (proof.wanted || !shots.is_empty()) && !wanted {
        proof.request = Some(proof.frames.len());
    }
    proof.wanted = wanted;
    let ms = proof.start.unwrap().elapsed().as_secs_f64() * 1000.;
    proof.frames.push(ms);
}

fn verify(bytes: &[u8], regions: Vec<(Check, Rect)>) -> bool {
    let path = std::fs::canonicalize(JPEG).unwrap();
    println!("{} ({} bytes)", path.display(), bytes.len());
    let kind = ImageType::Extension("jpg");
    let formats = CompressedImageFormats::NONE;
    let image = Image::from_buffer(bytes, kind, formats, true, default(), default())
        .unwrap()
        .try_into_dynamic()
        .unwrap()
        .into_rgba8();
    let size = Vec2::new(image.width() as f32, image.height() as f32);
    let mut ok = regions.len() == EXPECTED_RECTS;
    let mut all_black = ok;
    for (Check(label, masked), rect) in regions {
        let min = ((rect.min * size).ceil() + INSET).as_uvec2();
        let max = ((rect.max * size).floor() - INSET).as_uvec2();
        let mut peak = 0;
        let mut sum = 0u64;
        let mut count = 0;
        for y in min.y..max.y {
            for x in min.x..max.x {
                for &c in &image.get_pixel(x, y).0[..3] {
                    peak = peak.max(c);
                    sum += u64::from(c);
                    count += 1;
                }
            }
        }
        let black = count > 0 && peak <= BLACK_THRESHOLD;
        all_black &= black;
        let pass = if masked { black } else { sum > 60 * count };
        println!("{} {label}", if pass { "PASS" } else { "FAIL" });
        ok &= pass;
    }
    if all_black {
        eprintln!("window was not drawn (screen locked or display asleep?)");
    }
    ok
}

fn finish(
    window: Single<&Window>,
    camera: Single<(&Camera, &GlobalTransform)>,
    ui: Query<(&Check, &ComputedNode, &UiGlobalTransform)>,
    sprites: Query<(&Check, &Sprite, &GlobalTransform)>,
    proof: Res<Proof>,
    rx: NonSend<mpsc::Receiver<Vec<u8>>>,
    mut exit: MessageWriter<AppExit>,
) {
    if let (Some(request), Some(arrival)) = (proof.request, proof.arrival)
        && proof.frames.len() > arrival + 3
        && let Ok(bytes) = rx.try_recv()
    {
        let frames = &proof.frames;
        let mut sorted = frames.clone();
        sorted.sort_by(f64::total_cmp);
        println!(
            "Approximate First–Last elapsed ms: median {:.3}, request {:.3}, arrival + next three {:.3?}",
            sorted[sorted.len() / 2],
            frames[request],
            &frames[arrival..=arrival + 3]
        );
        let mut regions = Vec::with_capacity(EXPECTED_RECTS);
        let size = window.physical_size().as_vec2();
        for (&check, node, t) in &ui {
            let half = node.size * 0.5;
            let center = t.transform_point2(Vec2::ZERO);
            let rect = Rect::from_corners((center - half) / size, (center + half) / size);
            regions.push((check, rect));
        }
        for (&check, sprite, t) in &sprites {
            let half = sprite.custom_size.unwrap() * 0.5;
            let project = |p: Vec2| {
                camera
                    .0
                    .world_to_viewport(camera.1, t.transform_point(p.extend(0.)))
                    .unwrap()
                    * window.scale_factor()
                    / size
            };
            regions.push((check, Rect::from_corners(project(-half), project(half))));
        }
        exit.write(if verify(&bytes, regions) {
            AppExit::Success
        } else {
            AppExit::error()
        });
    } else if proof.fired.is_some_and(|t| t.elapsed().as_secs() >= 10) {
        eprintln!(
            "no picture uploaded — if the screen is locked or the display asleep, macOS does not draw the window"
        );
        exit.write(AppExit::error());
    }
}

fn main() -> AppExit {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || serve(listener, tx));
    let storage =
        Path::new(JPEG).with_file_name(format!("proof-{}-{}", std::process::id(), addr.port()));
    std::fs::create_dir(&storage).unwrap();
    let result = App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "duckpanel screenshot proof".into(),
                resolution: (800, 600).into(),
                ..default()
            }),
            ..default()
        }))
        .add_plugins(DuckpanelPlugin {
            key: "proof".into(),
            options: Options {
                endpoint: format!("http://{addr}"),
                attach_screenshot: true,
                capture_errors: true,
                flush_at: 1,
                storage_directory: Some(storage.clone()),
                ..default()
            },
        })
        .insert_resource(ClearColor(Color::srgb(0.3, 0.6, 0.9)))
        .insert_non_send(rx)
        .init_resource::<Proof>()
        .add_systems(Startup, scene)
        .add_systems(First, |mut p: ResMut<Proof>, dp: Res<Duckpanel>| {
            p.start = Some(Instant::now());
            p.wanted |= dp.screenshot_wanted();
        })
        .add_systems(Update, fail)
        .add_observer(|_: On<ScreenshotCaptured>, mut p: ResMut<Proof>| {
            p.arrival = Some(p.frames.len())
        })
        .add_systems(Last, (measure, finish).chain())
        .run();
    if let Err(error) = std::fs::remove_dir_all(storage) {
        eprintln!("Could not remove proof storage: {error}");
    }
    result
}

#[test]
fn accepts_only_screenshots() {
    assert_eq!(reply(json!({})), json!({}));
    let batch = json!({"events":[{"event":"$error","props":{"$attachments":[
        {"kind":"logs","id":"a"},{"kind":"screenshot","id":"b"},{"kind":"screenshot","id":"c"}
    ]}}]});
    assert_eq!(
        reply(batch),
        json!({"attachments":[{"id":"b","token":"t"},{"id":"c","token":"t"}]})
    );
}
