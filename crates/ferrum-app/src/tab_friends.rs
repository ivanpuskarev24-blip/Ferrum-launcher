use crate::app::*;
use crate::i18n::tr;
use crate::theme;
use eframe::egui;
use ferrum_core::net::friends::{self, Friend, Presence};
use ferrum_core::net::share::Owner;
use ferrum_core::net::tunnel::PathKind;
use ferrum_core::tf;

fn ago(secs: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let d = now.saturating_sub(secs);
    if d < 90 {
        tr("только что")
    } else if d < 3600 {
        tf!("{} мин назад", d / 60)
    } else if d < 86400 {
        tf!("{} ч назад", d / 3600)
    } else {
        tf!("{} дн назад", d / 86400)
    }
}

impl App {
    pub fn start_presence(&mut self) {
        if self.presence.is_some() || self.presence_starting {
            return;
        }
        if self.presence_retry_at.is_some_and(|at| std::time::Instant::now() < at) {
            return;
        }
        self.presence_retry_at = None;
        self.presence_starting = true;
        self.friends = friends::load_friends(&self.core.paths);
        let (paths, name, n, share) = (self.core.paths.clone(), self.core.config.username.clone(), self.notifier(), self.share.clone());
        self.rt.spawn(async move {
            let res = Presence::start(&paths, &name, share).await.map(std::sync::Arc::new).map_err(|e| format!("{e:#}"));
            n.send(Msg::PresenceStarted(res));
        });
    }

    pub fn ui_friends(&mut self, ui: &mut egui::Ui) {
        if self.friends.is_empty() && self.presence.is_none() {
            self.friends = friends::load_friends(&self.core.paths);
        }
        self.start_presence();
        self.ensure_lan_listener();
        let my_code = friends::my_code(&self.core.paths);

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(tr("Ваш код приглашения")).strong());
                    ui.small(tr("Добавьте друг друга по кодам — тогда будет виден статус и совместные миры."));
                });
                if let Some(p) = &self.presence {
                    let shown = p.my_code.clone();
                    if ui.button(tr("Копировать код")).clicked() {
                        ui.ctx().copy_text(shown);
                        self.friend_msg = Some(tr("Код скопирован — отправьте его другу").to_string());
                    }
                } else {
                    ui.weak(tr("Подключение…"));
                }
            });
            if let Some(p) = &self.presence {
                ui.add(egui::TextEdit::singleline(&mut p.my_code.as_str())
                    .font(egui::TextStyle::Monospace)
                    .desired_width(ui.available_width())
                    .interactive(false));
            }
            ui.separator();
            let mut share_worlds = self.core.config.share_worlds;
            if ui
                .checkbox(&mut share_worlds, tr("Разрешить друзьям входить в мои миры"))
                .on_hover_text(tr("Друзья из списка увидят открытый мир или сервер и смогут получить список нужных модов. Миры, скриншоты, пароли и токены не передаются."))
                .changed()
            {
                self.core.config.share_worlds = share_worlds;
                let _ = self.core.config.save(&self.core.paths);
                if !share_worlds {
                    self.share.set(Owner::Game, None);
                    self.share.set(Owner::Server, None);
                }
            }
            ui.small(tr("Чтобы открыть мир, запустите Minecraft и выберите «Открыть для сети». Друг увидит кнопку «Играть вместе»."));
        });
        self.update_presence_status();
        if self.presence_starting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(tr("Подключение к сети друзей…"));
            });
        }
        if let Some(e) = self.presence_error.clone() {
            ui.colored_label(theme::BAD, tf!("Сеть друзей недоступна: {}", e));
            if ui.button(tr("Повторить подключение")).clicked() {
                self.presence_retry_at = None;
                self.presence_error = None;
                self.start_presence();
            }
        }

        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.friend_code).hint_text(tr("Код друга")).desired_width(300.0));
            ui.add(egui::TextEdit::singleline(&mut self.friend_name).hint_text(tr("Имя (как показывать)")).desired_width(150.0));
            if ui.add_enabled(!self.friend_code.trim().is_empty(), egui::Button::new(tr("Добавить"))).clicked() {
                let full = self.friend_code.trim().to_string();
                match friends::parse_code(&full) {
                    Ok(id) if id == my_code => self.friend_msg = Some(tr("Это ваш собственный код").to_string()),
                    Ok(id) if self.friends.iter().any(|f| f.id == id) => {
                        // повторное добавление обновляет адрес друга
                        for f in self.friends.iter_mut().filter(|f| f.id == id) {
                            f.addr = full.clone();
                        }
                        let _ = friends::save_friends(&self.core.paths, &self.friends);
                        if let Some(p) = &self.presence {
                            p.set_friends(self.friends.iter().map(|f| f.id.clone()).collect());
                        }
                        self.friend_msg = Some(tr("Адрес друга обновлён. Повторно проверяю соединение.").to_string());
                    }
                    Ok(id) => {
                        let name = if self.friend_name.trim().is_empty() { tf!("Друг {}", self.friends.len() + 1) } else { self.friend_name.trim().to_string() };
                        self.friends.push(Friend { id, name, addr: full.clone() });
                        let _ = friends::save_friends(&self.core.paths, &self.friends);
                        if let Some(p) = &self.presence {
                            p.set_friends(self.friends.iter().map(|f| f.id.clone()).collect());
                        }
                        self.friend_code.clear();
                        self.friend_name.clear();
                        self.friend_msg = Some(tr("Друг добавлен. Пусть он добавит ваш код у себя — тогда вы увидите друг друга.").to_string());
                    }
                    Err(e) => self.friend_msg = Some(format!("{e:#}")),
                }
            }
        });
        if let Some(m) = &self.friend_msg {
            ui.weak(m);
        }

        if let Some(e) = &self.join_error {
            ui.colored_label(theme::BAD, tf!("Не получилось зайти: {}", e));
        }

        let snap = self.presence.as_ref().map(|p| p.snapshot()).unwrap_or_default();
        let mut remove: Option<String> = None;
        let mut join: Option<Friend> = None;
        let can_join = self.can_join();
        ui.add_space(6.0);
        if self.friends.is_empty() {
            ui.weak(tr("Список пуст. Добавьте код друга выше."));
        }
        egui::ScrollArea::vertical().id_salt("friends_list").show(ui, |ui| {
            for f in &self.friends {
                let st = snap.get(&f.id).cloned().unwrap_or_default();
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        let (dot, color) = if st.online { ("●", theme::OK) } else { ("●", egui::Color32::GRAY) };
                        ui.colored_label(color, dot);
                        ui.strong(&f.name);
                        if st.online && !st.nick.is_empty() && st.nick != f.name {
                            ui.weak(format!("({})", st.nick));
                        }
                        if st.online {
                            if !st.status.is_empty() {
                                ui.label(&st.status);
                            }
                            if let Some(error) = &st.last_error {
                                ui.colored_label(theme::WARN, tr("связь нестабильна")).on_hover_text(error);
                            }
                            if let Some(ms) = st.rtt_ms {
                                let c = if ms < 60 { theme::OK } else if ms < 150 { theme::WARN } else { theme::BAD };
                                ui.colored_label(c, tf!("пинг {} мс", ms));
                            }
                            match st.path {
                                Some(PathKind::Direct) => {
                                    ui.colored_label(theme::OK, tr("прямое соединение"));
                                }
                                Some(PathKind::Relay) => {
                                    ui.colored_label(theme::WARN, tr("через ретранслятор"));
                                }
                                _ => {}
                            }
                        } else if st.rejected {
                            ui.colored_label(theme::WARN, tr("не добавил ваш код к себе"));
                        } else if let Some(error) = &st.last_error {
                            let label = if st.last_seen > 0 {
                                tf!("нет ответа · был {}", ago(st.last_seen))
                            } else {
                                tr("нет ответа")
                            };
                            ui.weak(label).on_hover_text(error);
                        } else if st.last_seen > 0 {
                            ui.weak(tf!("не в сети · был {}", ago(st.last_seen)));
                        } else {
                            ui.weak(tr("не в сети"));
                        }
                        if ui.small_button(tr("Удалить")).clicked() {
                            remove = Some(f.id.clone());
                        }
                    });
                    if let Some(h) = st.hosting.as_ref().filter(|_| st.online) {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(tf!("Открыт мир «{}» · {} {} · модов: {}", h.title, h.loader.label(), h.mc_version, h.mods));
                            let button = egui::Button::new(egui::RichText::new(tr("Играть вместе")).strong().color(theme::accent()));
                            if ui.add_enabled(can_join, button).clicked() {
                                join = Some(f.clone());
                            }
                        });
                    }
                });
            }
        });
        if let Some(f) = join {
            match self.presence.as_ref().and_then(|p| p.link(&f)) {
                Some(link) => self.play_together(Some(link), Some(f.id), String::new()),
                None => self.join_error = Some(tr("код друга повреждён — удалите его и добавьте заново")),
            }
        }
        if let Some(id) = remove {
            self.friends.retain(|f| f.id != id);
            let _ = friends::save_friends(&self.core.paths, &self.friends);
            if let Some(p) = &self.presence {
                p.set_friends(self.friends.iter().map(|f| f.id.clone()).collect());
            }
        }
        if self.net_host.is_some() || self.net_join.is_some() || !self.lan_worlds.is_empty() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(700));
        }
        egui::CollapsingHeader::new(tr("Дополнительное подключение по коду"))
            .id_salt("friends_manual_p2p")
            .default_open(false)
            .show(ui, |ui| self.ui_network(ui));
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(5));
    }
}
