//! cargo run -p bevy_duckpanel --example screenshot --features screenshot
use bevy::{
    image::{CompressedImageFormats, ImageType},
    prelude::*,
    render::view::screenshot::ScreenshotCaptured,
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
    time::Instant,
};

const JPEG: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/screenshot-proof.jpg"
);

fn reply(batch: Value) -> Value {
    let mut tokens = vec![];
    for event in batch["events"].as_array().unwrap() {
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
        let mut socket = socket.unwrap();
        let mut reader = BufReader::new(&socket);
        let mut lines = reader.by_ref().lines().map(Result::unwrap);
        let request = lines.next().unwrap();
        let mut length = 0;
        for line in lines.take_while(|l| !l.is_empty()) {
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = n.trim().parse().unwrap();
            }
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).unwrap();
        let upload = request.starts_with("PUT /v1/attachments/");
        let body = if upload {
            std::fs::write(JPEG, &bytes).unwrap();
            json!({})
        } else if request.starts_with("POST /v1/batch?") {
            reply(if bytes.starts_with(&[0x1f, 0x8b]) {
                serde_json::from_reader(flate2::read::GzDecoder::new(&bytes[..])).unwrap()
            } else {
                serde_json::from_slice(&bytes).unwrap()
            })
        } else {
            json!({})
        }
        .to_string();
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        if upload {
            let _ = tx.send(bytes);
        }
    }
}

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
    commands.spawn((
        secret,
        DuckpanelMask,
        children![Text::new("SECRET 4111 1111")],
    ));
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
    regions: Vec<(Check, Rect)>,
}

fn fail(mut proof: ResMut<Proof>) -> Result {
    if proof.frames.len() == 60 {
        proof.fired = Some(Instant::now());
        return Err(BevyError::error("screenshot proof"));
    }
    Ok(())
}

// Static, axis-aligned scene. Store normalized coordinates so JPEG resizing is harmless.
fn measure(
    mut proof: ResMut<Proof>,
    dp: Res<Duckpanel>,
    window: Single<&Window>,
    camera: Single<(&Camera, &GlobalTransform)>,
    ui: Query<(&Check, &ComputedNode, &UiGlobalTransform)>,
    sprites: Query<(&Check, &Sprite, &GlobalTransform)>,
) {
    if proof.wanted && !dp.screenshot_wanted() && proof.request.is_none() {
        proof.request = Some(proof.frames.len());
        let size = window.physical_size().as_vec2();
        for (&check, node, t) in &ui {
            let half = node.size * 0.5;
            let center = t.transform_point2(Vec2::ZERO);
            let rect = Rect::from_corners((center - half) / size, (center + half) / size);
            proof.regions.push((check, rect));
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
            proof
                .regions
                .push((check, Rect::from_corners(project(-half), project(half))));
        }
    }
    let ms = proof.start.unwrap().elapsed().as_secs_f64() * 1000.;
    proof.frames.push(ms);
}

fn verify(bytes: &[u8], proof: &Proof) -> bool {
    println!("{JPEG} ({} bytes)", bytes.len());
    let kind = ImageType::Extension("jpg");
    let formats = CompressedImageFormats::NONE;
    let image = Image::from_buffer(bytes, kind, formats, true, default(), default())
        .unwrap()
        .try_into_dynamic()
        .unwrap()
        .into_rgba8();
    let size = Vec2::new(image.width() as f32, image.height() as f32);
    let mut ok = proof.regions.len() == 5;
    for &(Check(label, masked), rect) in &proof.regions {
        let min = (rect.min * size).ceil().as_uvec2() + 4;
        let max = (rect.max * size)
            .floor()
            .as_uvec2()
            .saturating_sub(UVec2::splat(4));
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
        let pass = count > 0 && if masked { peak <= 24 } else { sum > 60 * count };
        println!("{} {label}", if pass { "PASS" } else { "FAIL" });
        ok &= pass;
    }
    ok
}

fn finish(
    mut proof: ResMut<Proof>,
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
        exit.write(if verify(&bytes, &proof) {
            AppExit::Success
        } else {
            AppExit::error()
        });
        proof.fired = None;
    } else if proof.fired.is_some_and(|t| t.elapsed().as_secs() >= 10) {
        eprintln!(
            "No completed screenshot proof within 10 s (request {:?}, arrival {:?}, waiting for JPEG)",
            proof.request, proof.arrival
        );
        exit.write(AppExit::error());
    }
}

fn main() -> AppExit {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || serve(listener, tx));
    App::new()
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
                storage_directory: Some(
                    Path::new(JPEG).with_file_name(format!("proof-{}", addr.port())),
                ),
                ..default()
            },
        })
        .insert_resource(ClearColor(Color::srgb(0.3, 0.6, 0.9)))
        .insert_non_send(rx)
        .init_resource::<Proof>()
        .add_systems(Startup, scene)
        .add_systems(First, |mut p: ResMut<Proof>| p.start = Some(Instant::now()))
        .add_systems(
            Update,
            (fail, |mut p: ResMut<Proof>, dp: Res<Duckpanel>| {
                p.wanted = dp.screenshot_wanted()
            })
                .chain(),
        )
        .add_observer(|_: On<ScreenshotCaptured>, mut p: ResMut<Proof>| {
            p.arrival = Some(p.frames.len())
        })
        .add_systems(Last, (measure, finish).chain())
        .run()
}

#[test]
fn accepts_only_screenshots() {
    let batch = json!({"events":[{"event":"$error","props":{"$attachments":[
        {"kind":"logs","id":"a"},{"kind":"screenshot","id":"b"},{"kind":"screenshot","id":"c"}
    ]}}]});
    assert_eq!(
        reply(batch),
        json!({"attachments":[{"id":"b","token":"t"},{"id":"c","token":"t"}]})
    );
}
