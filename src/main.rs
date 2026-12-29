use std::sync::{
    OnceLock,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::Duration;

use azalea::{
    NoState,
    ecs::query::With,
    entity::metadata::Player,
    pathfinder::{PathfinderOpts, goals::RadiusGoal},
    player::GameProfileComponent,
    prelude::*,
};
#[allow(unused_imports)]
use azalea::pathfinder::PathfinderClientExt;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Config {
    api_key: String,
    model: String,
    server: String,
    bot_name: String,
    owner: String,
}

struct State {
    config: Config,
    http: reqwest::Client,
    follow: AtomicBool,
    busy: AtomicBool,
    ticks: AtomicU32,
}

static STATE: OnceLock<State> = OnceLock::new();

#[tokio::main]
async fn main() -> AppExit {
    let text = std::fs::read_to_string("config.toml")
        .expect("Нет файла config.toml: скопируй config.example.toml");
    let config: Config = toml::from_str(&text).expect("Ошибка в config.toml");

    let account = Account::offline(&config.bot_name);
    let server = config.server.clone();
    let state = State {
        config,
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("Не удалось создать HTTP-клиент"),
        follow: AtomicBool::new(false),
        busy: AtomicBool::new(false),
        ticks: AtomicU32::new(0),
    };
    let _ = STATE.set(state);

    ClientBuilder::new()
        .set_handler(handle)
        .start(account, server.as_str())
        .await
}

async fn handle(bot: Client, event: Event, _: NoState) -> anyhow::Result<()> {
    let Some(state) = STATE.get() else {
        return Ok(());
    };
    match event {
        Event::Login => println!("Бот зашёл на сервер"),
        Event::Tick => {
            // раз в секунду обновляем путь к хозяину
            if state.ticks.fetch_add(1, Ordering::Relaxed) % 20 == 0
                && state.follow.load(Ordering::Relaxed)
            {
                follow_owner(&bot, &state.config.owner);
            }
        }
        Event::Chat(chat) => {
            let (Some(sender), text) = chat.split_sender_and_content() else {
                return Ok(());
            };
            // слушаем только хозяина
            if sender != state.config.owner {
                return Ok(());
            }
            match text.trim().to_lowercase().as_str() {
                "за мной" => {
                    state.follow.store(true, Ordering::Relaxed);
                    bot.chat("Иду за тобой");
                }
                "стой" => {
                    state.follow.store(false, Ordering::Relaxed);
                    bot.stop_pathfinding();
                    bot.chat("Стою");
                }
                _ => {
                    // не больше одного запроса одновременно
                    if state.busy.swap(true, Ordering::SeqCst) {
                        return Ok(());
                    }
                    let reply = match ask_ai(state, &text).await {
                        Ok(reply) => reply,
                        Err(error) => {
                            eprintln!("Ошибка ИИ: {error}");
                            "Не могу ответить, попробуй позже".to_string()
                        }
                    };
                    bot.chat(clean(&reply));
                    state.busy.store(false, Ordering::SeqCst);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn follow_owner(bot: &Client, owner: &str) {
    let target = bot.any_entity_by::<&GameProfileComponent, With<Player>>(
        |profile: &GameProfileComponent| profile.name == owner,
    );
    if let Some(target) = target {
        // не ломаем блоки по дороге
        bot.start_goto_with_opts(
            RadiusGoal::new(target.position(), 3.0),
            PathfinderOpts::new().allow_mining(false),
        );
    }
}

async fn ask_ai(state: &State, question: &str) -> anyhow::Result<String> {
    let response = state
        .http
        .post("https://integrate.api.nvidia.com/v1/chat/completions")
        .bearer_auth(&state.config.api_key)
        .json(&json!({
            "model": state.config.model,
            "max_tokens": 1000,
            "messages": [
                {"role": "system", "content": "Ты напарник в Майнкрафте. Отвечай по-русски, дружелюбно, одним коротким предложением, без разметки."},
                {"role": "user", "content": question}
            ]
        }))
        .send()
        .await?;

    if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Ok("Лимит запросов, подожди минутку".to_string());
    }

    let body: Value = response.error_for_status()?.json().await?;
    body["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("пустой ответ"))
}

/// Чат Майнкрафта: одна строка до 256 символов, без команд.
fn clean(text: &str) -> String {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|&c| c != '§')
        .collect();
    let line: String = line.trim().trim_start_matches('/').chars().take(250).collect();
    if line.is_empty() { "...".to_string() } else { line }
}
