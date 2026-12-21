#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_log;
mod backdrop;
mod cache;
mod detail;
mod engine;
mod model;
#[cfg(windows)]
mod network;
mod placement;
mod popover;
mod pricing;
mod proxy;
mod quota;
mod quota_history;
mod quota_popup;
mod session_metadata;
mod settings;
mod sources;
mod sync;
mod updates;

use std::{fs, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::Instant};

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, LogicalSize, Manager, PhysicalSize, Rect, RunEvent, State, Url,
    WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window, WindowEvent,
};

use app_log::AppLog;
use detail::{Detail, Sort};
use engine::{current_span, CollectionStatus, Engine, Interaction, Update};
use model::{Activity, Period, SessionPage, Summary};
use popover::Popover;
use quota::{QuotaCache, QuotaRefresh, Quotas};
use quota::reset_forecast::{self, CodexResetForecast, CodexResetForecastCache};
use quota::sampler::Sampler;
use quota_history::{HistoryPreview, QuotaKey};
use settings::{Language, Preferences, PreferencesStore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const WINDOW: &str = "details";
const DEFAULT_OPACITY: u8 = 88;
const MIN_OPACITY: u8 = 65;
const DEFAULT_FONT_SCALE: u8 = 100;
const FONT_SCALES: [u8; 3] = [DEFAULT_FONT_SCALE, 110, 120];
const DEFAULT_SIZE: LogicalSize<f64> = LogicalSize::new(432.0, 880.0);
const MIN_SIZE: LogicalSize<f64> = LogicalSize::new(330.0, 370.0);

#[derive(Default)]
struct WindowMemory
{
    view: Mutex<Value>,
    cached_activity: Mutex<Option<Activity>>,
    displayed_size: Mutex<Option<PhysicalSize<u32>>>,
    backdrop: Mutex<Option<backdrop::Backdrop>>,
    appearance: Mutex<SavedAppearance>,
    popover: Mutex<Popover>,
    quota_popup: Mutex<quota_popup::Popup>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Appearance
{
    opacity: u8,
    font_scale: u8,
}

impl Default for Appearance
{
    fn default() -> Self
    {
        Self { opacity: DEFAULT_OPACITY, font_scale: DEFAULT_FONT_SCALE }
    }
}

// The settings panel edits only the style. Window dimensions come from the native client area.
#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SavedAppearance
{
    #[serde(flatten)]
    style: Appearance,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_size: Option<LogicalSize<f64>>,
}

impl SavedAppearance
{
    fn set_style(&mut self, root: &Path, style: Appearance) -> Result<(), String>
    {
        let next = Self { style, ..*self };
        next.save(root)?;
        *self = next;
        Ok(())
    }

    fn save(&self, root: &Path) -> Result<(), String>
    {
        let temporary = root.join("appearance.tmp");
        let encoded = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        fs::write(&temporary, encoded).and_then(|_| fs::rename(&temporary, root.join("appearance.json")))
            .map_err(|_| "Could not save appearance.".to_string())
    }
}

fn app_data_root() -> PathBuf
{
    if let Some(path) = std::env::var_os("TOKEN_MONITOR_LITE_DATA_DIR").map(PathBuf::from).filter(|path| path.is_absolute())
    {
        return path;
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("TokenMonitorLite")
}

fn app_navigation(url: &Url) -> bool
{
    url.scheme() == "tauri" || url.host_str() == Some("tauri.localhost") ||
        (cfg!(debug_assertions) && url.host_str() == Some("127.0.0.1"))
}

fn show_details(app: &AppHandle, anchor: Option<Rect>) -> tauri::Result<()>
{
    if let Some(window) = app.get_webview_window(WINDOW)
    {
        if window.is_visible()? { window.set_focus()?; }
        return Ok(());
    }
    let memory = app.state::<WindowMemory>();
    memory.popover.lock().expect("popover").opening();
    let icon = anchor.or_else(|| app.tray_by_id("usage").and_then(|tray| tray.rect().ok().flatten()));
    let preferred = memory.appearance.lock().expect("appearance").window_size.unwrap_or(DEFAULT_SIZE);
    let placement = placement::for_tray(app, icon, preferred);
    let size = placement.as_ref().map_or(preferred, |target| target.logical_size);
    let engine = app.state::<Arc<Engine>>();
    let home = {
        let view = memory.view.lock().expect("view state");
        view["view"].as_str().is_none_or(|name| name == "home") && view["selection"].is_null()
    };
    // Give the new WebView the cached graph before the usage worker starts its opening scan.
    *memory.cached_activity.lock().expect("cached activity") =
        if home { engine.cached_activity().ok().flatten() } else { None };
    let window = WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::App("index.html".into()))
        // DWM can paint the native title behind the transparent WebView2 header.
        .title("")
        .inner_size(size.width, size.height)
        .min_inner_size(MIN_SIZE.width.min(size.width), MIN_SIZE.height.min(size.height))
        .decorations(false)
        .shadow(false)
        .skip_taskbar(true)
        .theme(Some(tauri::Theme::Dark))
        .transparent(true)
        .background_color(tauri::window::Color(0, 0, 0, 0))
        .visible(false)
        .focused(false)
        .data_directory(app_data_root().join("WebView2"))
        .on_navigation(app_navigation)
        .build()?;
    engine.interact(Interaction::Window(true));
    if let Some(target) = placement
    {
        // Move to the tray's monitor before applying the size in that monitor's DPI.
        window.set_position(target.position)?;
        window.set_size(target.size)?;
        window.set_position(target.position)?;
    }
    let material = backdrop::apply(&window);
    *memory.backdrop.lock().expect("window material") = Some(material);
    // A smaller monitor can clamp the opening size without changing the user's preference.
    let displayed = window.inner_size().ok();
    *memory.displayed_size.lock().expect("window size") = displayed;
    Ok(())
}

#[tauri::command]
fn details_ready(window: WebviewWindow) -> tauri::Result<()>
{
    // The transparent host stays hidden while WebView2 loads the panel.
    if !window.is_visible()?
    {
        window.show()?;
        window.set_focus()?;
    }
    Ok(())
}

fn open(app: &AppHandle, anchor: Option<Rect>)
{
    if let Err(error) = show_details(app, anchor)
    {
        if let Some(log) = app.try_state::<Arc<AppLog>>()
        {
            log.write(format_args!("panel open result=failed error={error}"));
        }
        eprintln!("Unable to open details: {error}");
        if let Some(tray) = app.tray_by_id("usage")
        {
            let language = app.state::<Arc<PreferencesStore>>().get().language.resolve();
            let message = if language == Language::Chinese { "Token Monitor Lite · 无法打开 WebView2" }
                else { "Token Monitor Lite · Could not open WebView2" };
            let _ = tray.set_tooltip(Some(message));
        }
    }
}

#[tauri::command]
fn remember_size(app: AppHandle)
{
    let Some(window) = app.get_webview_window(WINDOW) else { return };
    if window.is_minimized().unwrap_or(false) { return; }
    let (Ok(scale), Ok(size)) = (window.scale_factor(), window.inner_size()) else { return };
    let memory = app.state::<WindowMemory>();
    let mut displayed = memory.displayed_size.lock().expect("window size");
    if *displayed == Some(size) { return; }
    let logical = size.to_logical::<f64>(scale);
    if logical.width < MIN_SIZE.width || logical.height < MIN_SIZE.height { return; }

    let mut stored = memory.appearance.lock().expect("appearance");
    stored.window_size = Some(logical);
    match stored.save(&app_data_root())
    {
        Ok(()) => *displayed = Some(size),
        Err(error) => app.state::<Arc<AppLog>>().write(format_args!("panel size save result=failed error={error}")),
    }
}

#[tauri::command]
fn dismiss_window(window: WebviewWindow) -> Result<(), String>
{
    close_details(window.app_handle()).map_err(|error| error.to_string())
}

fn close_details(app: &AppHandle) -> tauri::Result<()>
{
    let Some(window) = app.get_webview_window(WINDOW) else { return Ok(()) };
    app.state::<WindowMemory>().popover.lock().expect("popover").closing();
    remember_size(app.clone());
    quota_popup::destroy(app);
    window.destroy()
}

fn panel_blur(owner: &Window)
{
    if quota_popup::is_visible(owner.app_handle())
    {
        // A focus transfer between the two WebViews can notify the old window first.
        let owner = owner.clone();
        tauri::async_runtime::spawn(async move {
            let _ = owner.app_handle().clone().run_on_main_thread(move || close_if_blurred(&owner));
        });
    }
    else { close_if_blurred(owner); }
}

fn close_if_blurred(owner: &Window)
{
    let app = owner.app_handle();
    if !owner.is_visible().unwrap_or(false) || owner.is_focused().unwrap_or(false) || quota_popup::is_focused(app)
    {
        return;
    }
    let point = app.cursor_position().ok();
    let should_close = app.state::<WindowMemory>().popover.lock().expect("popover").blur(point, Instant::now());
    if should_close { let _ = close_details(app); }
}

#[tauri::command]
fn get_view_state(
    memory: State<'_, WindowMemory>, quotas: State<'_, Arc<QuotaCache>>,
    reset_forecast: State<'_, Arc<CodexResetForecastCache>>, store: State<'_, Arc<PreferencesStore>>,
) -> Value
{
    let preferences = store.get();
    let cached_reset_forecast = (preferences.quotas.tools.codex && preferences.quotas.codex_reset_forecast)
        .then(|| reset_forecast.cached())
        .flatten();
    json!({
        "view": memory.view.lock().expect("view state").clone(),
        "backdrop": memory.backdrop.lock().expect("window material").unwrap_or_default(),
        "appearance": memory.appearance.lock().expect("appearance").style,
        "preferences": preferences,
        "systemLanguage": Language::System.resolve(),
        "cachedActivity": *memory.cached_activity.lock().expect("cached activity"),
        "cachedQuotas": quotas.cached(preferences.quotas.tools),
        "cachedCodexResetForecast": cached_reset_forecast,
    })
}

#[tauri::command]
fn set_preferences(
    app: AppHandle, store: State<'_, Arc<PreferencesStore>>, engine: State<'_, Arc<Engine>>,
    preferences: Preferences, period: Period,
) -> Result<(), String>
{
    let previous = store.save(preferences.clone())?;
    if previous.quotas.tools != preferences.quotas.tools
        || previous.quotas.refresh_minutes != preferences.quotas.refresh_minutes
        || previous.collection.tools != preferences.collection.tools
    {
        app.state::<Sampler>().settings_changed();
    }
    if !preferences.quotas.tools.codex || !preferences.quotas.codex_reset_forecast
    {
        app.state::<Arc<CodexResetForecastCache>>().clear();
    }
    if previous.collection != preferences.collection || previous.quotas.tools.any() != preferences.quotas.tools.any()
    {
        engine.settings_changed(period, previous.collection.tools != preferences.collection.tools);
    }
    if previous.collection.tools != preferences.collection.tools || previous.quotas.tools != preferences.quotas.tools
    {
        app.state::<Arc<sync::Sync>>().sync_now();
    }
    if previous.language != preferences.language
    {
        if let Some(tray) = app.tray_by_id("usage")
        {
            let chinese = preferences.language.resolve() == Language::Chinese;
            if let Ok(menu) = tray_menu(&app, chinese) { let _ = tray.set_menu(Some(menu)); }
            let summary = app.state::<Arc<sync::Sync>>().summary(Period::Today)
                .unwrap_or_else(|| engine.summary(Period::Today).unwrap_or_default());
            let _ = tray.set_tooltip(Some(tooltip(&summary, chinese)));
        }
    }
    if !previous.auto_update && preferences.auto_update
    {
        updates::check_automatically(&app);
    }
    Ok(())
}

#[tauri::command]
async fn get_collection_status(engine: State<'_, Arc<Engine>>) -> Result<CollectionStatus, String>
{
    let engine = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.collection_status()
        .map_err(|_| "Could not read collection status.".to_string())).await.map_err(|error| error.to_string())?
}

#[tauri::command]
fn remember_view(memory: State<'_, WindowMemory>, view: Value)
{
    *memory.view.lock().expect("view state") = view;
}

fn decode_appearance(bytes: &[u8]) -> SavedAppearance
{
    let mut stored = serde_json::from_slice::<SavedAppearance>(bytes).unwrap_or_else(|_| {
        // Keep the style if dimensions are malformed. Version 0.1.1 stored only opacity.
        let style = serde_json::from_slice::<Appearance>(bytes)
            .or_else(|_| serde_json::from_slice::<u8>(bytes).map(|opacity| Appearance { opacity, ..Appearance::default() }))
            .unwrap_or_default();
        SavedAppearance { style, window_size: None }
    });
    if !(MIN_OPACITY..=100).contains(&stored.style.opacity) { stored.style.opacity = DEFAULT_OPACITY; }
    if !FONT_SCALES.contains(&stored.style.font_scale) { stored.style.font_scale = DEFAULT_FONT_SCALE; }
    stored.window_size = stored.window_size.filter(|size| size.width >= MIN_SIZE.width && size.height >= MIN_SIZE.height);
    stored
}

#[tauri::command]
fn set_appearance(memory: State<'_, WindowMemory>, appearance: Appearance) -> Result<(), String>
{
    if !(MIN_OPACITY..=100).contains(&appearance.opacity)
        || !FONT_SCALES.contains(&appearance.font_scale)
    {
        return Err("Invalid appearance settings.".into());
    }
    memory.appearance.lock().expect("appearance").set_style(&app_data_root(), appearance)
}

#[tauri::command]
async fn get_summary(engine: State<'_, Arc<Engine>>, period: Period) -> Result<Summary, String>
{
    let engine = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut result = engine.summary(period).map_err(|_| "Could not read the usage summary.".to_string())?;
        if engine.tracked_tools().antigravity
        {
            (result.antigravity_local, result.antigravity_pb_only) = engine.sources.antigravity_status();
        }
        Ok(result)
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn get_activity(engine: State<'_, Arc<Engine>>, force: bool) -> Result<Activity, String>
{
    let engine = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.activity(force))
        .await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn get_quotas(app: AppHandle, mode: QuotaRefresh) -> Result<Quotas, String>
{
    tauri::async_runtime::spawn_blocking(move || {
        let engine = app.state::<Arc<Engine>>();
        let settings = app.state::<Arc<PreferencesStore>>().get().quotas;
        let snapshot = app.state::<Arc<QuotaCache>>().read(&engine.sources, settings, mode);
        app.state::<Arc<sync::Sync>>().quota_changed();
        snapshot
    }).await.map_err(|error| error.to_string())
}

#[tauri::command]
async fn get_codex_reset_forecast(app: AppHandle, force: bool) -> Result<Option<CodexResetForecast>, String>
{
    let quotas = app.state::<Arc<PreferencesStore>>().get().quotas;
    if !quotas.tools.codex || !quotas.codex_reset_forecast
    {
        return Ok(None);
    }
    let cache = app.state::<Arc<CodexResetForecastCache>>().inner().clone();
    let log = app.state::<Arc<AppLog>>().inner().clone();
    tauri::async_runtime::spawn_blocking(move || Some(cache.get(force, &log)))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn open_codex_reset_forecast_page(window: WebviewWindow) -> Result<(), &'static str>
{
    if window.label() != WINDOW { return Err("Invalid window."); }
    reset_forecast::open_page()
}

#[tauri::command]
fn record_banked_reset_panel(
    quotas: State<'_, Arc<QuotaCache>>, limits_view: bool, codex_enabled: bool, read_failed: bool, count: Option<u64>, rendered: bool,
    observed_at: Option<[Option<i64>; 2]>,
)
{
    quotas.record_banked_reset_panel(limits_view, codex_enabled, read_failed, count, rendered, observed_at.unwrap_or_default());
}

#[tauri::command]
async fn refresh_prices(app: AppHandle) -> Result<Quotas, String>
{
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<Arc<Engine>>().refresh_prices()?;
        let tools = app.state::<Arc<PreferencesStore>>().get().quotas.tools;
        app.state::<Arc<QuotaCache>>().cached(tools).ok_or_else(|| "Quota forecast is unavailable.".to_string())
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn reset_quota_forecast(
    quotas: State<'_, Arc<QuotaCache>>, store: State<'_, Arc<PreferencesStore>>, key: QuotaKey,
) -> Result<Quotas, String>
{
    let tools = store.get().quotas.tools;
    let quotas = quotas.inner().clone();
    tauri::async_runtime::spawn_blocking(move || quotas.reset_forecast(&key, tools)).await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn get_quota_history(
    quotas: State<'_, Arc<QuotaCache>>, store: State<'_, Arc<PreferencesStore>>, key: QuotaKey,
) -> Result<HistoryPreview, String>
{
    if !store.get().quotas.tools.contains(key.tool()) { return Err("This quota is disabled.".into()); }
    let quotas = quotas.inner().clone();
    tauri::async_runtime::spawn_blocking(move || quotas.history(&key)).await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn list_sessions(
    engine: State<'_, Arc<Engine>>, period: Period, tool: Option<String>, query: String, page: u32, preview: Option<bool>,
) -> Result<SessionPage, String>
{
    let engine = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        engine.sessions(period, tool.as_deref(), &query, page, preview.unwrap_or(false))
            .map_err(|_| "Could not list the sessions.".into())
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn get_session_detail(
    engine: State<'_, Arc<Engine>>, period: Period, tool: String, session_id: String, sort: Sort, page: u32,
) -> Result<Option<Detail>, String>
{
    let engine = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let span = current_span(period);
        let session = engine.cache.session(period, &engine.scope_key(&span), &tool, &session_id)
            .map_err(|_| "Could not open the session.".to_string())?;
        Ok(session.map(|session| detail::read(&engine.sources, session, &span, sort, page)))
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
fn refresh(engine: State<'_, Arc<Engine>>, period: Period)
{
    engine.refresh(period);
}

fn scanner_path() -> std::io::Result<PathBuf>
{
    let app = std::env::current_exe()?;
    let bundled = app.with_file_name("tokscale.exe");
    if !cfg!(debug_assertions) || bundled.is_file()
    {
        return Ok(bundled);
    }
    Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../vendor/tokscale.exe"))
}

fn tray_menu(app: &AppHandle, chinese: bool) -> tauri::Result<Menu<tauri::Wry>>
{
    let show = MenuItem::with_id(app, "open", if chinese { "打开" } else { "Open" }, true, None::<&str>)?;
    let update = MenuItem::with_id(app, "refresh", if chinese { "刷新" } else { "Refresh" }, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", if chinese { "退出" } else { "Exit" }, true, None::<&str>)?;
    Menu::with_items(app, &[&show, &update, &quit])
}

fn compact_tokens(tokens: u64) -> String
{
    let units = [(1_000, "K"), (1_000_000, "M"), (1_000_000_000, "B"), (1_000_000_000_000, "T")];
    let Some(mut index) = units.iter().rposition(|(divisor, _)| tokens >= *divisor)
        else { return tokens.to_string() };
    let scaled = |divisor: u64| (u128::from(tokens) * 10 + u128::from(divisor / 2)) / u128::from(divisor);
    if index + 1 < units.len() && scaled(units[index].0) >= 10_000 { index += 1; }
    let (divisor, unit) = units[index];
    let value = scaled(divisor);
    if value % 10 == 0 { format!("{}{unit}", value / 10) }
    else { format!("{}.{}{unit}", value / 10, value % 10) }
}

fn tooltip(summary: &Summary, chinese: bool) -> String
{
    if summary.updated_at.is_none()
    {
        return if summary.failure.is_some()
        {
            if chinese { "今日数据读取失败" } else { "Could not read today's usage" }
        }
        else if chinese { "正在读取今日用量…" } else { "Reading today's usage…" }.into();
    }
    let tokens = compact_tokens(summary.usage.tokens);
    let cost = match summary.usage.cost_usd
    {
        Some(value) if summary.usage.missing_price =>
            format!("${value:.4} {}", if chinese { "已计价" } else { "priced subtotal" }),
        Some(value) => format!("${value:.4}"),
        None => if chinese { "暂无估价" } else { "Price unavailable" }.into(),
    };
    let mut value = format!("{} {tokens} tokens · {cost}", if chinese { "今日" } else { "Today" });
    if summary.failure.is_some() { value.push_str(if chinese { " · 上次结果" } else { " · Last result" }); }
    value
}

fn main()
{
    #[cfg(windows)]
    if let Some(proxy) = network::proxy_server(std::env::args_os().skip(1).filter_map(|arg| arg.into_string().ok()))
    {
        // Forward the shortcut's setting to every HTTP worker before Tauri starts its threads.
        std::env::set_var(network::PROXY_SERVER_ENV, proxy);
    }
    tauri::Builder::default()
        .manage(WindowMemory::default())
        .plugin(tauri_plugin_single_instance::init(|app, _, _| open(app, None)))
        .invoke_handler(tauri::generate_handler![
            details_ready, dismiss_window, get_view_state, remember_view, remember_size, set_appearance, set_preferences, get_collection_status,
            get_summary, get_activity, get_quotas, get_codex_reset_forecast, open_codex_reset_forecast_page,
            record_banked_reset_panel, get_quota_history, reset_quota_forecast, refresh_prices,
            quota_popup::set_quota_popup, quota_popup::report_quota_popup, list_sessions, get_session_detail, refresh,
            updates::update_status, updates::check_updates, updates::download_update, updates::install_update,
            updates::open_update_releases, proxy::get_proxy_settings, proxy::set_proxy_settings,
            sync::get_sync_state, sync::test_sync_profile, sync::save_sync_profile, sync::activate_sync_profile,
            sync::remove_sync_profile, sync::set_sync_device, sync::set_sync_titles, sync::sync_immediately,
            sync::get_sync_view, sync::list_sync_sessions, sync::remove_sync_device
        ])
        .on_window_event(|window, event| {
            if window.label() == quota_popup::WINDOW
            {
                quota_popup::on_event(window.app_handle(), event);
                return;
            }
            if window.label() != WINDOW
            {
                return;
            }
            let app = window.app_handle();
            let memory = app.state::<WindowMemory>();
            match event
            {
                WindowEvent::CloseRequested { api, .. } =>
                {
                    api.prevent_close();
                    let _ = close_details(app);
                }
                WindowEvent::Resized(_) if window.is_minimized().unwrap_or(false) =>
                {
                    let _ = close_details(app);
                }
                WindowEvent::Destroyed =>
                {
                    quota_popup::destroy(app);
                    app.state::<Arc<Engine>>().interact(Interaction::Window(false));
                    *memory.backdrop.lock().expect("window material") = None;
                    #[cfg(windows)]
                    backdrop::release();
                }
                WindowEvent::Moved(_) => quota_popup::reposition(app),
                #[cfg(windows)]
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } =>
                {
                    let material = *memory.backdrop.lock().expect("window material");
                    // Size events can arrive before the new HWND has selected its corner treatment.
                    if let Some(backdrop::Backdrop::Accent | backdrop::Backdrop::None) = material
                    {
                        backdrop::resize(window);
                    }
                    quota_popup::reposition(app);
                }
                WindowEvent::Focused(true) =>
                {
                    memory.popover.lock().expect("popover").focus();
                }
                WindowEvent::Focused(false) if !window.is_focused().unwrap_or(false) =>
                {
                    panel_blur(window);
                }
                _ => {}
            }
        })
        .setup(|app| {
            let root = app_data_root();
            fs::create_dir_all(&root)?;
            proxy::initialize(&root);
            let log = Arc::new(AppLog::new(&root));
            app.manage(log.clone());
            let preferences = Arc::new(PreferencesStore::load(&root));
            app.manage(preferences.clone());
            app.manage(updates::Updates::new(app.handle(), &root));
            let chinese = preferences.get().language.resolve() == Language::Chinese;
            let handle = app.handle().clone();
            let prices = Arc::new(pricing::Pricing::open(&root.join("tokscale"))?);
            let quotas = Arc::new(QuotaCache::new(&root, log.clone()));
            app.manage(Arc::new(CodexResetForecastCache::new()));
            let panel = handle.clone();
            let display_cache = quotas.clone();
            let display_preferences = preferences.clone();
            let (sampler, usage_signal) = Sampler::start(quotas.clone(), preferences.clone(), prices.clone(), move || {
                if let Some(sync) = panel.try_state::<Arc<sync::Sync>>() { sync.quota_changed(); }
                if panel.get_webview_window(WINDOW).is_some()
                {
                    if let Some(snapshot) = display_cache.cached(display_preferences.get().quotas.tools)
                    {
                        let _ = panel.emit_to(WINDOW, "quota-forecast-updated", snapshot);
                    }
                }
            })?;
            app.manage(quotas.clone());
            app.manage(sampler);
            let engine = Engine::start(&root, scanner_path()?, prices, preferences.clone(), usage_signal, log.clone(), move |period, revision, today| {
                if today.as_ref().is_some_and(|summary| !summary.refreshing && summary.failure.is_none() && summary.updated_at.is_some())
                {
                    if let Some(sync) = handle.try_state::<Arc<sync::Sync>>() { sync.usage_changed(); }
                }
                let callback_handle = handle.clone();
                let _ = handle.run_on_main_thread(move || {
                    if let (Some(summary), Some(tray)) = (today, callback_handle.tray_by_id("usage"))
                    {
                        let summary = callback_handle.try_state::<Arc<sync::Sync>>()
                            .and_then(|sync| sync.summary(Period::Today)).unwrap_or(summary);
                        let language = callback_handle.state::<Arc<PreferencesStore>>().get().language;
                        let _ = tray.set_tooltip(Some(tooltip(&summary, language.resolve() == Language::Chinese)));
                    }
                    if callback_handle.get_webview_window(WINDOW).is_some()
                    {
                        let _ = callback_handle.emit_to(WINDOW, "usage-updated", Update { period, revision });
                    }
                });
            })?;
            let engine = Arc::new(engine);
            app.manage(engine.clone());
            let sync_handle = app.handle().clone();
            let sync = sync::Sync::start(&root, engine, quotas, preferences, move || {
                let handle = sync_handle.clone();
                let _ = sync_handle.run_on_main_thread(move || {
                    if handle.get_webview_window(WINDOW).is_some() { let _ = handle.emit_to(WINDOW, "sync-updated", ()); }
                    if let Some(tray) = handle.tray_by_id("usage")
                    {
                        let summary = handle.try_state::<Arc<sync::Sync>>().and_then(|sync| sync.summary(Period::Today))
                            .unwrap_or_else(|| handle.state::<Arc<Engine>>().summary(Period::Today).unwrap_or_default());
                        let chinese = handle.state::<Arc<PreferencesStore>>().get().language.resolve() == Language::Chinese;
                        let _ = tray.set_tooltip(Some(tooltip(&summary, chinese)));
                    }
                });
            })?;
            app.manage(sync);
            let menu = tray_menu(app.handle(), chinese)?;
            TrayIconBuilder::with_id("usage")
                .icon(app.default_window_icon().expect("application icon").clone())
                .tooltip("Token Monitor Lite")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref()
                {
                    "open" => open(app, None),
                    "refresh" =>
                    {
                        app.state::<Arc<Engine>>().interact(Interaction::Refresh);
                        app.state::<Arc<sync::Sync>>().sync_now();
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Ok(snapshot) = get_quotas(app.clone(), QuotaRefresh::Manual).await
                            {
                                let _ = app.emit_to(WINDOW, "quota-forecast-updated", snapshot);
                            }
                        });
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    let app = tray.app_handle();
                    match event
                    {
                        TrayIconEvent::Enter { rect, .. } | TrayIconEvent::Move { rect, .. } =>
                        {
                            app.state::<Arc<Engine>>().tray_hover(Some(rect));
                        }
                        TrayIconEvent::Leave { .. } => app.state::<Arc<Engine>>().tray_hover(None),
                        TrayIconEvent::Click { button: MouseButton::Left, button_state, position, rect, .. } =>
                        {
                            let memory = app.state::<WindowMemory>();
                            let open_or_loading = app.get_webview_window(WINDOW).is_some();
                            if button_state == MouseButtonState::Down
                            {
                                memory.popover.lock().expect("popover").tray_down(open_or_loading, position, Instant::now());
                                return;
                            }
                            let closes = memory.popover.lock().expect("popover").tray_up(open_or_loading, position, Instant::now());
                            if closes
                            {
                                let _ = close_details(app);
                            }
                            else
                            {
                                let size: PhysicalSize<u32> = rect.size.to_physical(1.0);
                                let anchor = if size.width > 0 && size.height > 0 { rect }
                                    else { Rect { position: position.into(), size: PhysicalSize::new(1, 1).into() } };
                                open(app, Some(anchor));
                            }
                        }
                        _ => {}
                    }
                })
                .build(app)?;
            let saved = fs::read(app_data_root().join("appearance.json")).unwrap_or_default();
            *app.state::<WindowMemory>().appearance.lock().expect("appearance") = decode_appearance(&saved);
            log.write(format_args!("startup result=ready"));
            updates::start(app.handle().clone());
            if std::env::args_os().any(|arg| arg == "--open")
            {
                open(app.handle(), None);
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Token Monitor Lite initialization failed")
        .run(|app, event| {
            match event
            {
                RunEvent::ExitRequested { api, code: None, .. } => api.prevent_exit(),
                RunEvent::ExitRequested { code: Some(code), .. } =>
                {
                    remember_size(app.clone());
                    app.state::<Arc<sync::Sync>>().shutdown();
                    app.state::<Arc<Engine>>().shutdown();
                    app.state::<Sampler>().shutdown();
                    app.state::<Arc<AppLog>>().write(format_args!("shutdown code={code}"));
                }
                _ => {}
            }
        });
}

#[cfg(test)]
mod tests
{
    use super::*;

    #[test]
    fn migrates_the_old_opacity_and_reads_independent_text_scale()
    {
        let before = decode_appearance(b"72");
        assert_eq!((before.style.opacity, before.style.font_scale), (72, 100));
        assert_eq!(before.window_size, None);
        let after = decode_appearance(br#"{"opacity":90,"fontScale":120}"#);
        assert_eq!((after.style.opacity, after.style.font_scale), (90, 120));
        assert_eq!(after.window_size, None);
    }

    #[test]
    fn appearance_round_trips_logical_size_across_style_changes_and_restart()
    {
        let root = std::env::temp_dir().join(format!("lite-appearance-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let file = root.join("appearance.json");
        let mut saved = decode_appearance(br#"{"opacity":80,"fontScale":100}"#);
        let physical = PhysicalSize::new(775_u32, 1082_u32);
        saved.window_size = Some(physical.to_logical(1.5));
        saved.save(&root).unwrap();
        let mut loaded = decode_appearance(&fs::read(&file).unwrap());
        assert_eq!((loaded.style.opacity, loaded.style.font_scale), (80, 100));
        loaded.set_style(&root, Appearance { opacity: 95, font_scale: 110 }).unwrap();
        let restored = decode_appearance(&fs::read(&file).unwrap());
        assert_eq!((restored.style.opacity, restored.style.font_scale), (95, 110));
        assert_eq!(restored.window_size.unwrap().to_physical::<u32>(1.5), physical);
        fs::remove_file(file).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn invalid_window_size_does_not_reset_the_style()
    {
        for bytes in [
            r#"{"opacity":80,"fontScale":110,"windowSize":{"width":0,"height":0}}"#,
            r#"{"opacity":80,"fontScale":110,"windowSize":{"width":540}}"#,
        ]
        {
            let saved = decode_appearance(bytes.as_bytes());
            assert_eq!((saved.style.opacity, saved.style.font_scale), (80, 110));
            assert_eq!(saved.window_size, None);
        }
    }

    #[test]
    fn tray_compacts_totals_at_the_same_unit_boundaries_as_details()
    {
        assert_eq!(compact_tokens(999), "999");
        assert_eq!(compact_tokens(1_250), "1.3K");
        assert_eq!(compact_tokens(999_950), "1M");
        assert_eq!(compact_tokens(51_896_280), "51.9M");
        assert_eq!(compact_tokens(1_008_000_000), "1B");
    }
}
