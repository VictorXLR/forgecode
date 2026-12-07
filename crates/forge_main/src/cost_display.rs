use chrono::{Local, Utc};
use colored::Colorize;
use forge_api::{
    Conversation, ConversationUsageRecord, CostPeriod, CostReport, CostSource, DailySpendPoint,
    ModelCostBreakdown, Usage,
};

use crate::info::Info;
use crate::porcelain::Porcelain;

/// Optional active conversation usage snapshot shown in the header strip when
/// `:cost` is invoked inside an interactive session.
#[derive(Clone, Debug)]
pub struct ActiveSessionSnapshot {
    /// Total tokens or prompt/completion usage accumulated in the current
    /// session.
    pub usage: Usage,
    /// Estimated USD cost of the active session (using reported cost or model
    /// rate fallback).
    pub estimated_cost: f64,
    /// Cost source classification for the active session.
    pub cost_source: CostSource,
}

impl ActiveSessionSnapshot {
    /// Builds an active session snapshot from a loaded `Conversation`,
    /// estimating cost using reported provider values with model-pricing
    /// fallback.
    ///
    /// Returns `None` when the conversation has no recorded token/cost usage.
    ///
    /// # Arguments
    ///
    /// * `conversation` - Active conversation to summarize.
    pub fn from_conversation(conversation: &Conversation) -> Option<Self> {
        let usage = conversation.accumulated_usage()?;
        let now = Utc::now();
        let record = ConversationUsageRecord::from_context(
            conversation.id,
            conversation.title.clone(),
            now,
            None,
            conversation.context.as_ref(),
        );
        let mut estimated_cost = 0.0_f64;
        let mut cost_source = CostSource::Unknown;
        for turn in &record.turns {
            let (cost, source, _savings) = turn.resolve_cost();
            estimated_cost += cost;
            cost_source = cost_source.combine(source);
        }

        Some(Self { usage, estimated_cost, cost_source })
    }
}

/// Formats a `CostReport` into a rich, terminal-native dashboard with summary
/// cards, a 5-window comparison table, daily trend sparkline and bars, model
/// breakdown, cache savings, and top sessions.
///
/// # Arguments
///
/// * `report` - Aggregated spend report across standard windows and the focused
///   window.
/// * `active_session` - Optional current interactive session snapshot to
///   surface alongside historical spend.
pub fn format_cost_report(
    report: &CostReport,
    active_session: Option<&ActiveSessionSnapshot>,
) -> String {
    let mut out = String::new();

    // 1. Header Card + KPI Strip + Projection
    out.push_str(&render_header_box(report, active_session));
    out.push('\n');

    // Empty state check across all standard windows + focused window
    let any_activity = report.windows.iter().any(|w| w.turns > 0) || report.focused.turns > 0;
    if !any_activity {
        out.push_str(&render_empty_state(report));
        return out;
    }

    // 2. Multi-window Spend Overview Table (24h, 7d, 30d, 90d, Month [+ All])
    out.push_str(&render_windows_table(report));
    out.push('\n');

    // 3. Daily Activity & Spend Trend for focused window
    if report.focused.turns > 0 {
        out.push_str(&render_daily_activity(report));
        out.push('\n');
    }

    // 4. Breakdown by Model for focused window
    if !report.by_model.is_empty() {
        out.push_str(&render_model_breakdown(report));
        out.push('\n');
    }

    // 5. Cache Efficiency & Unit Economics for focused window
    if report.focused.turns > 0 {
        out.push_str(&render_efficiency_summary(report));
        out.push('\n');
    }

    // 6. Top Sessions by Spend for focused window
    if !report.top_sessions.is_empty() {
        out.push_str(&render_top_sessions(report));
        out.push('\n');
    }

    // 7. Footnote & Usage Hint
    out.push_str(&render_footer(report));

    out
}

/// Formats a `CostReport` as machine-readable tab-separated output using
/// `Porcelain`.
///
/// # Arguments
///
/// * `report` - Aggregated spend report.
pub fn format_cost_porcelain(report: &CostReport) -> String {
    let mut info = Info::new();
    for w in &report.windows {
        info = info
            .add_title(w.period.short_label())
            .add_key_value("Label", &w.label)
            .add_key_value("Cost USD", format!("{:.6}", w.total_cost))
            .add_key_value("Daily Avg USD", format!("{:.6}", w.daily_avg_cost))
            .add_key_value("Prompt Tokens", w.prompt_tokens.to_string())
            .add_key_value("Cached Tokens", w.cached_tokens.to_string())
            .add_key_value("Completion Tokens", w.completion_tokens.to_string())
            .add_key_value("Cache Hit Pct", format!("{:.2}", w.cache_hit_rate))
            .add_key_value("Cache Savings USD", format!("{:.6}", w.cache_savings))
            .add_key_value("Sessions", w.sessions.to_string())
            .add_key_value("Turns", w.turns.to_string())
            .add_key_value("Source", w.cost_source.label());
    }

    Porcelain::from(&info).uppercase_headers().to_string()
}

/// Formats a `CostReport` as pretty-printed JSON.
///
/// # Arguments
///
/// * `report` - Aggregated spend report.
///
/// # Errors
///
/// Returns an error if JSON serialization fails.
pub fn format_cost_json(report: &CostReport) -> anyhow::Result<String> {
    Ok(serde_json::to_string_pretty(report)?)
}

fn render_header_box(
    report: &CostReport,
    active_session: Option<&ActiveSessionSnapshot>,
) -> String {
    let scope_badge = if report.workspace_scoped {
        "Current Workspace".yellow().bold().to_string()
    } else {
        "All Workspaces".cyan().bold().to_string()
    };

    let focus_badge = format!("Focus: {}", report.focused.label)
        .bright_white()
        .bold()
        .to_string();

    let title_line = format!(
        "{}  {}  {}  {}  {}",
        "ESTIMATED SPEND".bold().white(),
        "·".dimmed(),
        scope_badge,
        "·".dimmed(),
        focus_badge
    );

    let find_cost = |p: CostPeriod| {
        report
            .windows
            .iter()
            .find(|w| w.period == p)
            .map(|w| w.total_cost)
            .unwrap_or(0.0)
    };

    let kpi_line = format!(
        "{} {}  {}  {} {}  {}  {} {}  {}  {} {}  {}  {} {}",
        "24h".dimmed(),
        format_usd_colored(find_cost(CostPeriod::Last24Hours), report.focused_period == CostPeriod::Last24Hours),
        "│".dimmed(),
        "7d".dimmed(),
        format_usd_colored(find_cost(CostPeriod::Last7Days), report.focused_period == CostPeriod::Last7Days),
        "│".dimmed(),
        "30d".dimmed(),
        format_usd_colored(find_cost(CostPeriod::Last30Days), report.focused_period == CostPeriod::Last30Days),
        "│".dimmed(),
        "90d".dimmed(),
        format_usd_colored(find_cost(CostPeriod::Last90Days), report.focused_period == CostPeriod::Last90Days),
        "│".dimmed(),
        report.projection.month_label.as_str().dimmed(),
        format_usd_colored(find_cost(CostPeriod::CurrentMonth), report.focused_period == CostPeriod::CurrentMonth),
    );

    let proj = &report.projection;
    let projection_line = format!(
        "{} {}  {}  {} {} {}",
        "Month Pace:".dimmed(),
        format!("{}/day", format_usd(proj.daily_pace)).white().bold(),
        "·".dimmed(),
        format!("Projected {}:", proj.month_label).dimmed(),
        format!("~{}", format_usd(proj.projected_month_total))
            .green()
            .bold(),
        format!("(day {}/{})", proj.days_elapsed, proj.days_in_month).dimmed(),
    );

    let mut lines = vec![title_line, kpi_line, projection_line];

    if let Some(session) = active_session {
        let prompt = *session.usage.prompt_tokens as u64;
        let cached = (*session.usage.cached_tokens as u64).min(prompt);
        let completion = *session.usage.completion_tokens as u64;
        let total = prompt.saturating_add(completion);
        let cache_pct = if prompt > 0 {
            (cached as f64 / prompt as f64) * 100.0
        } else {
            0.0
        };
        let session_line = format!(
            "{} {} {}  {}  {} tokens  {}  {:.1}% cached",
            "Active Session:".dimmed(),
            format_usd(session.estimated_cost).cyan().bold(),
            format!("({})", session.cost_source.label()).dimmed(),
            "·".dimmed(),
            format_tokens(total).white(),
            "·".dimmed(),
            cache_pct,
        );
        lines.push(session_line);
    }

    render_box(&lines)
}

fn render_box(lines: &[String]) -> String {
    let content_width = lines
        .iter()
        .map(|s| console::measure_text_width(s))
        .max()
        .unwrap_or(40)
        .max(60);
    let inner_width = content_width + 2;

    let mut out = String::new();
    out.push_str(&format!("{}\n", format!("┌{}┐", "─".repeat(inner_width)).dimmed()));
    for line in lines {
        let visible = console::measure_text_width(line);
        let pad = content_width.saturating_sub(visible);
        out.push_str(&format!(
            "{} {}{} {}\n",
            "│".dimmed(),
            line,
            " ".repeat(pad),
            "│".dimmed()
        ));
    }
    out.push_str(&format!("{}\n", format!("└{}┘", "─".repeat(inner_width)).dimmed()));
    out
}

fn render_empty_state(report: &CostReport) -> String {
    let scope_msg = if report.workspace_scoped {
        "in the current workspace"
    } else {
        "across your workspaces"
    };
    let mut out = String::new();
    out.push_str(&format!(
        "  {}\n",
        format!("No recorded LLM usage found {scope_msg} yet.").dimmed()
    ));
    out.push_str(&format!(
        "  {}\n",
        "Start a conversation and run :cost again to inspect spend and token efficiency.".dimmed()
    ));
    if report.workspace_scoped {
        out.push_str(&format!(
            "  {} {}\n",
            "Tip:".yellow().bold(),
            "Run :cost without --workspace to view spend across all workspaces.".dimmed()
        ));
    }
    out
}

fn render_windows_table(report: &CostReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("{}\n", "SPEND BY TIME WINDOW".bold().white()));

    let header = format!(
        "  {:<22} {:>10} {:>9} {:>11} {:>17} {:>8}  {:>8} {:>7}",
        "Window", "Est. Spend", "Trend", "Daily Avg", "Tokens (In/Out)", "Cached", "Sessions", "Turns"
    );
    out.push_str(&format!("{}\n", header.dimmed()));
    out.push_str(&format!("  {}\n", "─".repeat(99).dimmed()));

    for window in &report.windows {
        let is_focused = window.period == report.focused_period;
        let marker = if is_focused {
            "▸".cyan().bold().to_string()
        } else {
            " ".to_string()
        };

        let label_text = truncate_str(&window.label, 22);
        let label_styled = if is_focused {
            format!("{label_text:<22}").cyan().bold().to_string()
        } else {
            format!("{label_text:<22}").white().to_string()
        };

        let cost_raw = format!("{:>10}", format_usd(window.total_cost));
        let cost_styled = if is_focused {
            cost_raw.cyan().bold().to_string()
        } else if window.total_cost > 0.0 {
            cost_raw.white().bold().to_string()
        } else {
            cost_raw.dimmed().to_string()
        };

        let trend_styled = format_trend(window.delta_percent);
        let daily_raw = format!("{:>11}", format!("{}/d", format_usd(window.daily_avg_cost)));
        let daily_styled = if is_focused {
            daily_raw.white().to_string()
        } else {
            daily_raw.dimmed().to_string()
        };

        let tokens_pair = format!(
            "{}/{}",
            format_tokens(window.prompt_tokens),
            format_tokens(window.completion_tokens)
        );
        let tokens_styled = format!("{tokens_pair:>17}").dimmed().to_string();

        let cache_raw = if window.prompt_tokens > 0 {
            format!("{:>7.1}%", window.cache_hit_rate)
        } else {
            format!("{:>8}", "—")
        };
        let cache_styled = if window.cache_hit_rate >= 50.0 {
            cache_raw.green().to_string()
        } else if window.prompt_tokens > 0 {
            cache_raw.white().to_string()
        } else {
            cache_raw.dimmed().to_string()
        };

        let sessions_styled = format!("{:>8}", format_count(window.sessions as u64));
        let turns_styled = format!("{:>7}", format_count(window.turns as u64));

        out.push_str(&format!(
            "{marker} {label_styled} {cost_styled} {trend_styled} {daily_styled} {tokens_styled} {cache_styled}  {} {}\n",
            sessions_styled.dimmed(),
            turns_styled.dimmed()
        ));
    }

    out
}

fn render_daily_activity(report: &CostReport) -> String {
    let mut out = String::new();
    let series = &report.daily_series;
    if series.is_empty() {
        return out;
    }

    out.push_str(&format!(
        "{} {}\n",
        "DAILY SPEND TREND".bold().white(),
        format!("({})", report.focused.label).dimmed()
    ));

    let active_days = series.iter().filter(|d| d.turns > 0).count();
    let peak = series
        .iter()
        .max_by(|a, b| a.cost.total_cmp(&b.cost))
        .filter(|p| p.cost > 0.0);

    // Sparkline overview across the full focused series
    let sparkline = render_sparkline(series, 48);
    let first_label = series.first().map(|d| d.label.as_str()).unwrap_or("");
    let last_label = series.last().map(|d| d.label.as_str()).unwrap_or("");

    out.push_str(&format!(
        "  {} {} {}  {}  {}",
        first_label.dimmed(),
        sparkline.cyan(),
        last_label.dimmed(),
        "·".dimmed(),
        format!("{active_days}/{} active days", series.len()).dimmed(),
    ));
    if let Some(p) = peak {
        out.push_str(&format!(
            "  {}  {} {}",
            "·".dimmed(),
            "Peak:".dimmed(),
            format!("{} ({})", p.label, format_usd(p.cost)).yellow().bold(),
        ));
    }
    out.push('\n');

    // Horizontal bar breakdown for up to 7 most recent days that had activity
    // (or the last 7 days if all are active).
    let active_points: Vec<&DailySpendPoint> = series.iter().filter(|d| d.turns > 0).collect();
    let display_points: Vec<&DailySpendPoint> = if active_points.len() <= 7 {
        active_points
    } else {
        active_points[active_points.len() - 7..].to_vec()
    };

    if !display_points.is_empty() {
        let max_cost = display_points
            .iter()
            .map(|d| d.cost)
            .fold(0.0_f64, f64::max);
        let bar_width = 28usize;

        for point in display_points {
            let ratio = if max_cost > 0.0 {
                (point.cost / max_cost).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let bar = render_bar(ratio, bar_width);
            out.push_str(&format!(
                "  {}  {}  {:>9}  {}  {}\n",
                format!("{:<7}", point.label).dimmed(),
                bar,
                format_usd(point.cost).white().bold(),
                format!("{:>8} tok", format_tokens(point.tokens)).dimmed(),
                format!(
                    "({} {}, {} {})",
                    point.sessions,
                    if point.sessions == 1 { "session" } else { "sessions" },
                    point.turns,
                    if point.turns == 1 { "turn" } else { "turns" }
                )
                .dimmed(),
            ));
        }
    }

    out
}

fn render_model_breakdown(report: &CostReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{} {}\n",
        "SPEND BY MODEL".bold().white(),
        format!("({})", report.focused.label).dimmed()
    ));

    let header = format!(
        "  {:<32} {:<16} {:>9} {:>6} {:>16} {:>7} {:>6}",
        "Model", "Share", "Est. Cost", "Src", "Tokens (In/Out)", "Turns", "Sess."
    );
    out.push_str(&format!("{}\n", header.dimmed()));
    out.push_str(&format!("  {}\n", "─".repeat(98).dimmed()));

    const MAX_MODELS: usize = 8;
    let visible = &report.by_model[..report.by_model.len().min(MAX_MODELS)];
    for row in visible {
        out.push_str(&format_model_row(row));
    }

    if report.by_model.len() > MAX_MODELS {
        let rest = &report.by_model[MAX_MODELS..];
        let other_label = if rest.len() == 1 {
            "Other (1 model)".to_string()
        } else {
            format!("Other ({} models)", rest.len())
        };
        let mut rolled = ModelCostBreakdown { model: other_label, ..Default::default() };
        for item in rest {
            rolled.total_cost += item.total_cost;
            rolled.share_percent += item.share_percent;
            rolled.prompt_tokens = rolled.prompt_tokens.saturating_add(item.prompt_tokens);
            rolled.cached_tokens = rolled.cached_tokens.saturating_add(item.cached_tokens);
            rolled.completion_tokens = rolled
                .completion_tokens
                .saturating_add(item.completion_tokens);
            rolled.sessions += item.sessions;
            rolled.turns += item.turns;
            rolled.cost_source = rolled.cost_source.combine(item.cost_source);
            rolled.cache_savings += item.cache_savings;
        }
        out.push_str(&format_model_row(&rolled));
    }

    out
}

fn format_model_row(row: &ModelCostBreakdown) -> String {
    let model_name = truncate_str(&row.model, 32);
    let share_ratio = (row.share_percent / 100.0).clamp(0.0, 1.0);
    let bar = render_bar(share_ratio, 10);
    let share_pct = format!("{:>4.0}%", row.share_percent);
    let src_tag = match row.cost_source {
        CostSource::Reported => format!("{:>6}", "exact").green().to_string(),
        CostSource::Estimated => format!("{:>6}", "~est").cyan().to_string(),
        CostSource::Mixed => format!("{:>6}", "mixed").yellow().to_string(),
        CostSource::Unknown => format!("{:>6}", "?").red().to_string(),
    };
    let tokens_pair = format!(
        "{}/{}",
        format_tokens(row.prompt_tokens),
        format_tokens(row.completion_tokens)
    );

    format!(
        "  {} {bar} {} {:>9} {src_tag} {} {} {}\n",
        format!("{model_name:<32}").white(),
        share_pct.dimmed(),
        format_usd(row.total_cost).white().bold(),
        format!("{tokens_pair:>16}").dimmed(),
        format!("{:>7}", format_count(row.turns as u64)).dimmed(),
        format!("{:>6}", format_count(row.sessions as u64)).dimmed(),
    )
}

fn render_efficiency_summary(report: &CostReport) -> String {
    let f = &report.focused;
    let mut out = String::new();
    out.push_str(&format!(
        "{} {}\n",
        "EFFICIENCY & ECONOMICS".bold().white(),
        format!("({})", f.label).dimmed()
    ));

    let avg_per_session = if f.sessions > 0 {
        f.total_cost / (f.sessions as f64)
    } else {
        0.0
    };
    let avg_per_turn = if f.turns > 0 {
        f.total_cost / (f.turns as f64)
    } else {
        0.0
    };

    out.push_str(&format!(
        "  {:<22} {}  {}  {}  {}  {}\n",
        "Token Breakdown:".dimmed(),
        format!("In: {}", format_tokens(f.prompt_tokens)).white(),
        "·".dimmed(),
        format!(
            "Cached: {} ({:.1}%)",
            format_tokens(f.cached_tokens),
            f.cache_hit_rate
        )
        .green(),
        "·".dimmed(),
        format!("Out: {}", format_tokens(f.completion_tokens)).white(),
    ));

    if f.cache_savings > 0.0001 {
        let uncached_equiv = f.total_cost + f.cache_savings;
        let savings_pct = if uncached_equiv > 0.0 {
            (f.cache_savings / uncached_equiv) * 100.0
        } else {
            0.0
        };
        out.push_str(&format!(
            "  {:<22} {} {}\n",
            "Cache Savings:".dimmed(),
            format!("~{} saved", format_usd(f.cache_savings))
                .green()
                .bold(),
            format!("({savings_pct:.1}% reduction vs uncached input rates)").dimmed(),
        ));
    }

    out.push_str(&format!(
        "  {:<22} {} {}  {}  {} {}\n",
        "Unit Averages:".dimmed(),
        format_usd(avg_per_session).white().bold(),
        "/ session".dimmed(),
        "·".dimmed(),
        format_usd(avg_per_turn).white().bold(),
        "/ turn".dimmed(),
    ));

    out.push_str(&format!(
        "  {:<22} {} {}  {}  {} {}",
        "Cost Basis:".dimmed(),
        format_usd(f.reported_cost).green(),
        "API-reported".dimmed(),
        "·".dimmed(),
        format_usd(f.estimated_cost).cyan(),
        "rate-estimated".dimmed(),
    ));
    if f.unpriced_turns > 0 {
        let noun = if f.unpriced_turns == 1 { "turn" } else { "turns" };
        out.push_str(&format!(
            "  {}  {}",
            "·".dimmed(),
            format!("{} unpriced {noun}", format_count(f.unpriced_turns as u64)).yellow()
        ));
    }
    out.push('\n');

    out
}

fn render_top_sessions(report: &CostReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{} {}\n",
        "TOP SESSIONS BY SPEND".bold().white(),
        format!("({})", report.focused.label).dimmed()
    ));

    let header = format!(
        "  {:<34} {:<8} {:<24} {:>6} {:>10} {:>10}",
        "Session", "Date", "Primary Model", "Turns", "Tokens", "Est. Cost"
    );
    out.push_str(&format!("{}\n", header.dimmed()));
    out.push_str(&format!("  {}\n", "─".repeat(98).dimmed()));

    for session in &report.top_sessions {
        let title = truncate_str(&session.title, 34);
        let local_date = session
            .timestamp
            .with_timezone(&Local)
            .format("%b %d")
            .to_string();
        let model = truncate_str(&session.primary_model, 24);
        let total_tokens = session
            .prompt_tokens
            .saturating_add(session.completion_tokens);

        out.push_str(&format!(
            "  {} {} {} {} {} {}\n",
            format!("{title:<34}").white(),
            format!("{local_date:<8}").dimmed(),
            format!("{model:<24}").cyan(),
            format!("{:>6}", session.turns).dimmed(),
            format!("{:>10}", format_tokens(total_tokens)).dimmed(),
            format!("{:>10}", format_usd(session.total_cost))
                .white()
                .bold(),
        ));
    }

    out
}

fn render_footer(report: &CostReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "  {} {}\n",
        "Note:".dimmed(),
        "Uses exact API-reported costs when present and published list prices for token-only turns."
            .dimmed()
    ));
    let scope_hint = if report.workspace_scoped {
        "Remove --workspace for all workspaces."
    } else {
        "Add --workspace to scope to this repo."
    };
    out.push_str(&format!(
        "  {} {} {}\n",
        "Tip:".yellow().bold(),
        "Filter with :cost [24h|7d|30d|90d|month|all] [--workspace].".dimmed(),
        scope_hint.dimmed()
    ));
    out
}

fn render_sparkline(series: &[DailySpendPoint], max_width: usize) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if series.is_empty() {
        return String::new();
    }

    // Downsample evenly if series exceeds max_width (e.g. 90 days -> 45 buckets)
    let values: Vec<f64> = if series.len() <= max_width {
        series.iter().map(|d| d.cost).collect()
    } else {
        let chunk_size = (series.len() as f64 / max_width as f64).ceil() as usize;
        series
            .chunks(chunk_size.max(1))
            .map(|chunk| chunk.iter().map(|d| d.cost).sum::<f64>())
            .collect()
    };

    let max_val = values.iter().copied().fold(0.0_f64, f64::max);
    if max_val <= 0.0 {
        return "·".repeat(values.len());
    }

    values
        .into_iter()
        .map(|v| {
            if v <= 0.0 {
                '·'
            } else {
                let idx = ((v / max_val) * ((BLOCKS.len() - 1) as f64)).round() as usize;
                BLOCKS[idx.min(BLOCKS.len() - 1)]
            }
        })
        .collect()
}

fn render_bar(ratio: f64, width: usize) -> String {
    let clamped = ratio.clamp(0.0, 1.0);
    let filled = if clamped > 0.0 {
        ((clamped * width as f64).round() as usize).clamp(1, width)
    } else {
        0
    };
    let empty = width.saturating_sub(filled);
    format!(
        "{}{}",
        "█".repeat(filled).cyan(),
        "░".repeat(empty).dimmed()
    )
}

fn format_usd_colored(amount: f64, highlight: bool) -> String {
    let text = format_usd(amount);
    if highlight {
        text.cyan().bold().to_string()
    } else if amount > 0.0 {
        text.white().bold().to_string()
    } else {
        text.dimmed().to_string()
    }
}

fn format_trend(delta: Option<f64>) -> String {
    match delta {
        Some(pct) if pct.is_finite() => {
            if pct.abs() < 0.5 {
                format!("{:>9}", "0%").dimmed().to_string()
            } else if pct > 999.0 {
                format!("{:>9}", "↑>999%").red().to_string()
            } else if pct > 0.0 {
                format!("{:>9}", format!("↑{:.0}%", pct)).red().to_string()
            } else if pct < -999.0 {
                format!("{:>9}", "↓>999%").green().to_string()
            } else {
                format!("{:>9}", format!("↓{:.0}%", pct.abs()))
                    .green()
                    .to_string()
            }
        }
        _ => format!("{:>9}", "—").dimmed().to_string(),
    }
}

/// Formats a USD value cleanly across micro-cent to multi-thousand dollar
/// ranges.
///
/// # Arguments
///
/// * `amount` - Dollar value in USD.
pub fn format_usd(amount: f64) -> String {
    if !amount.is_finite() || amount <= 0.0 {
        return "$0.00".to_string();
    }
    if amount < 0.01 {
        return format!("${amount:.4}");
    }
    if amount < 1000.0 {
        return format!("${amount:.2}");
    }
    // Insert thousands separators for large dollar amounts
    let whole = amount.trunc() as u64;
    let cents = ((amount - amount.trunc()) * 100.0).round() as u64;
    if cents >= 100 {
        format!("${}.00", format_count(whole + 1))
    } else {
        format!("${}.{:02}", format_count(whole), cents)
    }
}

/// Formats a token count into compact human-readable units (`K`, `M`, `B`).
///
/// # Arguments
///
/// * `tokens` - Raw token count.
pub fn format_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000_000 {
        format!("{:.2}B", tokens as f64 / 1_000_000_000.0)
    } else if tokens >= 1_000_000 {
        format!("{:.2}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}K", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

fn format_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let clean = s.replace(['\n', '\r', '\t'], " ");
    let trimmed = clean.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars - 1).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone, Utc};
    use forge_api::{ConversationId, ConversationUsageRecord, TurnUsage};
    use pretty_assertions::assert_eq;

    use super::*;

    fn fixture_report() -> CostReport {
        let now = Utc.with_ymd_and_hms(2026, 12, 15, 12, 0, 0).unwrap();
        let records = vec![
            ConversationUsageRecord::new(
                ConversationId::generate(),
                now - Duration::hours(3),
                now - Duration::hours(3),
            )
            .title("Implement :cost command")
            .turns(vec![
                TurnUsage::default()
                    .model("anthropic/claude-sonnet-4")
                    .prompt_tokens(200_000u64)
                    .cached_tokens(150_000u64)
                    .completion_tokens(12_000u64)
                    .reported_cost(0.42),
            ]),
            ConversationUsageRecord::new(
                ConversationId::generate(),
                now - Duration::days(5),
                now - Duration::days(5),
            )
            .title("Database migration cleanup")
            .turns(vec![
                TurnUsage::default()
                    .model("openai/gpt-5.3-codex")
                    .prompt_tokens(500_000u64)
                    .cached_tokens(250_000u64)
                    .completion_tokens(40_000u64),
            ]),
        ];
        CostReport::build(&records, now, 0, CostPeriod::Last30Days, false)
    }

    #[test]
    fn test_format_usd_ranges() {
        assert_eq!(format_usd(0.0), "$0.00");
        assert_eq!(format_usd(-1.0), "$0.00");
        assert_eq!(format_usd(0.0042), "$0.0042");
        assert_eq!(format_usd(1.25), "$1.25");
        assert_eq!(format_usd(1234.56), "$1,234.56");
    }

    #[test]
    fn test_format_tokens_units() {
        assert_eq!(format_tokens(0), "0");
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(12_450), "12.4K");
        assert_eq!(format_tokens(3_250_000), "3.25M");
        assert_eq!(format_tokens(1_100_000_000), "1.10B");
    }

    #[test]
    fn test_format_cost_report_contains_all_sections() {
        let report = fixture_report();
        let rendered = format_cost_report(&report, None);
        let plain = console::strip_ansi_codes(&rendered);

        assert!(plain.contains("ESTIMATED SPEND"));
        assert!(plain.contains("SPEND BY TIME WINDOW"));
        assert!(plain.contains("Last 24 Hours"));
        assert!(plain.contains("Last 7 Days"));
        assert!(plain.contains("Last 30 Days"));
        assert!(plain.contains("Last 90 Days"));
        assert!(plain.contains("This Month (Dec 2026)"));
        assert!(plain.contains("DAILY SPEND TREND"));
        assert!(plain.contains("SPEND BY MODEL"));
        assert!(plain.contains("anthropic/claude-sonnet-4"));
        assert!(plain.contains("openai/gpt-5.3-codex"));
        assert!(plain.contains("EFFICIENCY & ECONOMICS"));
        assert!(plain.contains("TOP SESSIONS BY SPEND"));
        assert!(plain.contains("Implement :cost command"));
    }

    #[test]
    fn test_format_cost_report_empty_state() {
        let now = Utc.with_ymd_and_hms(2026, 12, 15, 12, 0, 0).unwrap();
        let report = CostReport::build(&[], now, 0, CostPeriod::Last30Days, true);
        let rendered = format_cost_report(&report, None);
        let plain = console::strip_ansi_codes(&rendered);

        assert!(plain.contains("No recorded LLM usage found in the current workspace yet."));
    }

    #[test]
    fn test_format_cost_porcelain_outputs_all_five_windows() {
        let report = fixture_report();
        let output = format_cost_porcelain(&report);
        let lines: Vec<&str> = output.lines().collect();

        // Header + 5 standard windows (24h, 7d, 30d, 90d, Month)
        assert_eq!(lines.len(), 6);
        assert!(lines[1].starts_with("24h"));
        assert!(lines[2].starts_with("7d"));
        assert!(lines[3].starts_with("30d"));
        assert!(lines[4].starts_with("90d"));
        assert!(lines[5].starts_with("Month"));
    }

    #[test]
    fn test_active_session_snapshot_from_conversation() {
        use forge_api::{Context, ContextMessage, Conversation, ModelId, Role, TextMessage, TokenCount};

        let usage = Usage {
            prompt_tokens: TokenCount::Actual(100_000),
            completion_tokens: TokenCount::Actual(5_000),
            total_tokens: TokenCount::Actual(105_000),
            cached_tokens: TokenCount::Actual(50_000),
            cost: Some(0.35),
        };
        let msg = ContextMessage::Text(
            TextMessage::new(Role::Assistant, "done").model(ModelId::new("anthropic/claude-sonnet-4")),
        );
        let context = Context::default().add_entry(
            forge_api::MessageEntry::from(msg).usage(usage),
        );
        let conv = Conversation::generate().context(context);

        let actual = ActiveSessionSnapshot::from_conversation(&conv)
            .expect("Active session snapshot should be produced");
        assert!((actual.estimated_cost - 0.35).abs() < 1e-6);
        assert_eq!(actual.cost_source, CostSource::Reported);
    }

    #[test]
    fn test_format_cost_json_is_valid_json() {
        let report = fixture_report();
        let json = format_cost_json(&report).expect("JSON formatting should succeed");
        let parsed: serde_json::Value =
            serde_json::from_str(&json).expect("Output should be valid JSON");

        assert_eq!(parsed["windows"].as_array().map(Vec::len), Some(5));
        assert_eq!(parsed["focused_period"], "last30_days");
    }
}
