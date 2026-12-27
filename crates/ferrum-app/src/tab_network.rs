use ferrum_core::tf;
use crate::i18n::tr;
use crate::app::*;
use crate::theme;
use eframe::egui;
use ferrum_core::net::{lan, tunnel};
use ferrum_core::server;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

impl App {
    /// Слушаем LAN-маячки (мир, открытый «для сети» в игре), чтобы одним кликом пробросить его другу.
    pub fn ensure_lan_listener(&mut self) {
        if self.lan_listening {
            return;
        }
        self.lan_listening = true;
        let (stop_tx, stop_rx) = watch::channel(false);
        self.lan_stop = Some(stop_tx);
        let n = self.notifier();
        self.rt.spawn(async move {
            let (wtx, mut wrx) = mpsc::unbounded_channel();
            tokio::spawn(lan::listen(wtx, stop_rx));
            while let Some(w) = wrx.recv().await {
                // собственный маячок «мир друга» не предлагаем открывать другу обратно
                if !w.motd.starts_with("Ferrum: ") {
                    n.send(Msg::LanWorld(w));
                }
            }
        });
    }

    fn start_host(&mut self) {
        let (port, share) = (self.net_port, self.share.clone());
        self.begin(tr("Открытие доступа"));
        let n = self.notifier();
        self.rt.spawn(async move {
            let res = tunnel::host(port, share).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::HostStarted(res));
        });
    }

    fn start_join(&mut self) {
        let (ticket, port) = (self.net_ticket_input.clone(), self.net_join_port);
        self.begin(tr("Подключение к другу"));
        let n = self.notifier();
        self.rt.spawn(async move {
            let res = match tokio::time::timeout(Duration::from_secs(90), tunnel::join(&ticket, port)).await {
                Err(_) => Err(tr("хост не отвечает (90 с) — проверьте код и что хост открыл доступ").to_string()),
                Ok(Err(e)) => Err(format!("{e:#}")),
                Ok(Ok(j)) => {
                    // мир друга появится в списке «Локальная сеть» без ввода адреса
                    let (stop_tx, stop_rx) = watch::channel(false);
                    tokio::spawn(lan::announce(tr("Ferrum: мир друга").into(), j.local_addr.port(), stop_rx));
                    Ok((j, stop_tx))
                }
            };
            n.send(Msg::JoinStarted(res));
        });
    }

    pub fn ui_network(&mut self, ui: &mut egui::Ui) {
        self.ensure_lan_listener();
        self.lan_worlds.retain(|(_, t)| t.elapsed() < Duration::from_secs(12));
        if self.net_host.is_some() || self.net_join.is_some() || !self.lan_worlds.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_millis(700));
        }

        ui.heading(tr("Подключение по коду без списка друзей"));
        ui.label(tr("Дополнительный режим: можно открыть доступ или подключиться по коду, даже если вы ещё не добавили друг друга в список. Соединение P2P, а при необходимости — через relay."));
        ui.separator();

        ui.heading(tr("Я хост — друг подключается ко мне"));
        let mut stop_host = false;
        if let Some(h) = &self.net_host {
            ui.colored_label(theme::OK, tr("Доступ открыт"));
            ui.label(tr("Код для друга:"));
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut h.ticket.as_str()).desired_width(520.0).font(egui::TextStyle::Monospace));
                if ui.button(tr("Копировать")).clicked() {
                    ui.ctx().copy_text(h.ticket.clone());
                }
            });
            ui.horizontal(|ui| {
                ui.small(tr("Короткий код (если у друга длинный не вставляется):"));
                if ui.small_button(tr("Копировать короткий")).clicked() {
                    ui.ctx().copy_text(h.short_ticket.clone());
                }
            });
            ui.small(tr("Если мир открыт из этого лаунчера, друг может нажать «Подключиться и играть» — сборка поставится сама."));
            ui.label(tf!("Сейчас подключений: {}", h.active.load(Ordering::Relaxed)));
            if ui.button(tr("Закрыть доступ")).clicked() {
                stop_host = true;
            }
        } else {
            ui.horizontal(|ui| {
                ui.label(tr("Какой порт открыть:"));
                ui.add(egui::DragValue::new(&mut self.net_port).range(1..=65535));
            });
            let mut pick: Option<u16> = None;
            for s in &self.servers {
                let props = server::read_properties(&server::data_dir(&self.core.paths, &s.id));
                let port = props.iter().find(|(k, _)| k == "server-port").and_then(|(_, v)| v.parse::<u16>().ok()).unwrap_or(25565);
                if ui.button(tf!("Мой сервер «{}» (порт {})", s.name, port)).clicked() {
                    pick = Some(port);
                }
            }
            for (w, _) in &self.lan_worlds {
                if ui.button(tf!("Мир в игре: «{}» (порт {})", w.motd, w.port)).clicked() {
                    pick = Some(w.port);
                }
            }
            if let Some(p) = pick {
                self.net_port = p;
            }
            ui.small(tr("Хотите сыграть в одиночном мире: в игре «Открыть для сети» — он появится в списке выше."));
            if ui.add_enabled(self.busy == 0, egui::Button::new(tr("Открыть доступ"))).clicked() {
                self.start_host();
            }
        }
        if stop_host {
            if let Some(h) = self.net_host.take() {
                h.stop();
            }
        }

        ui.add_space(10.0);
        ui.separator();
        ui.heading(tr("Я подключаюсь к другу"));
        let mut stop_join = false;
        if let Some(j) = &self.net_join {
            if j.alive.load(Ordering::Relaxed) {
                ui.colored_label(theme::OK, tr("Подключено"));
                match (j.path_kind(), j.rtt_ms()) {
                    (tunnel::PathKind::Direct, Some(ms)) => ui.label(tf!("Путь: напрямую, задержка {} мс", ms)),
                    (tunnel::PathKind::Relay, Some(ms)) => ui.label(tf!("Путь: через relay-сервер (медленнее), задержка {} мс", ms)),
                    _ => ui.label(tr("Путь: определяется…")),
                };
                let rc = j.reconnects.load(Ordering::Relaxed);
                if rc > 0 {
                    ui.small(tf!("Соединение восстановлено автоматически: {} раз", rc));
                }
                ui.label(tf!("В Minecraft: «Сетевая игра» → «Прямое подключение» → localhost:{}", j.local_addr.port()));
                ui.label(tr("Либо найдите «Ferrum: мир друга» в списке «Локальная сеть»."));
                ui.label(tf!("Сейчас подключений: {}", j.active.load(Ordering::Relaxed)));
            } else {
                ui.colored_label(theme::BAD, tr("Соединение потеряно и не восстановилось — отключитесь и подключитесь заново"));
            }
            if ui.button(tr("Отключиться")).clicked() {
                stop_join = true;
            }
        } else {
            ui.horizontal(|ui| {
                ui.label(tr("Код от друга:"));
                ui.add(egui::TextEdit::singleline(&mut self.net_ticket_input).desired_width(520.0).font(egui::TextStyle::Monospace));
            });
            ui.horizontal(|ui| {
                ui.label(tr("Локальный порт для игры:"));
                ui.add(egui::DragValue::new(&mut self.net_join_port).range(1024..=65535));
            });
            let can = self.busy == 0 && !self.net_ticket_input.trim().is_empty();
            let mut play = false;
            ui.horizontal_wrapped(|ui| {
                let button = egui::Button::new(egui::RichText::new(tr("Подключиться и играть")).strong().color(theme::accent()));
                play = ui
                    .add_enabled(can && self.game_running.is_none(), button)
                    .on_hover_text(tr("Лаунчер поставит такую же сборку, как у друга, запустит игру и зайдёт в его мир"))
                    .clicked();
                if ui.add_enabled(can, egui::Button::new(tr("Только туннель"))).on_hover_text(tr("Без запуска игры: даст адрес для прямого подключения")).clicked() {
                    self.start_join();
                }
            });
            if let Some(e) = &self.join_error {
                ui.colored_label(theme::BAD, tf!("Не получилось зайти: {}", e));
            }
            if play {
                let code = self.net_ticket_input.clone();
                self.play_together(None, None, code);
            }
        }
        if stop_join {
            if let Some(j) = self.net_join.take() {
                j.stop();
            }
            if let Some(s) = self.net_announce_stop.take() {
                let _ = s.send(true);
            }
        }
    }
}
