use ferrum_core::tf;
use crate::i18n::tr;
use crate::app::*;
use eframe::egui;

/// Сворачиваемый раздел настроек в рамке.
fn section(ui: &mut egui::Ui, id: &str, title: impl Into<String>, open: bool, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width().min(920.0));
        egui::CollapsingHeader::new(egui::RichText::new(title.into()).strong()).id_salt(id).default_open(open).show(ui, |ui| {
            egui::Grid::new(id).num_columns(2).spacing([14.0, 8.0]).show(ui, body);
        });
    });
    ui.add_space(6.0);
}

impl App {
    /// Блок «Аккаунт»: вход через Ely.by или офлайн-ник.
    fn ui_account(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong(tr("Аккаунт"));
        if let Some(a) = self.ely.clone() {
            ui.horizontal(|ui| {
                ui.label(tf!("Вход через Ely.by: {}", a.username));
                if ui.add_enabled(!self.ely_busy, egui::Button::new(tr("Выйти"))).clicked() {
                    self.ely_busy = true;
                    let (http, paths, n) = (self.core.http.clone(), self.core.paths.clone(), self.notifier());
                    self.rt.spawn(async move {
                        ferrum_core::auth::logout(&http, &paths).await;
                        n.send(Msg::ElyLoggedOut);
                    });
                }
            });
            ui.small(tr("Работают скины Ely.by и серверы с авторизацией Ely.by. Хранится токен, пароль не сохраняется."));
        } else {
            let mut submit = false;
            egui::Grid::new("ely_grid").num_columns(2).spacing([14.0, 6.0]).show(ui, |ui| {
                ui.label(tr("Логин или e-mail Ely.by"));
                ui.add(egui::TextEdit::singleline(&mut self.ely_login).desired_width(260.0));
                ui.end_row();
                ui.label(tr("Пароль"));
                let r = ui.add(egui::TextEdit::singleline(&mut self.ely_password).password(true).desired_width(260.0));
                submit |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.end_row();
                if self.ely_need_totp {
                    ui.label(tr("Код двухфакторной защиты"));
                    let r = ui.add(egui::TextEdit::singleline(&mut self.ely_totp).desired_width(120.0));
                    submit |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.end_row();
                }
            });
            ui.horizontal(|ui| {
                if ui.add_enabled(!self.ely_busy, egui::Button::new(tr("Войти"))).clicked() {
                    submit = true;
                }
                if self.ely_busy {
                    ui.spinner();
                }
            });
            if submit && !self.ely_busy {
                self.ely_busy = true;
                self.ely_error = None;
                let (http, n) = (self.core.http.clone(), self.notifier());
                let (l, p) = (self.ely_login.clone(), self.ely_password.clone());
                let t = Some(self.ely_totp.clone()).filter(|s| !s.trim().is_empty());
                self.rt.spawn(async move {
                    let r = ferrum_core::auth::login(&http, &l, &p, t.as_deref()).await;
                    n.send(Msg::ElyLogin(r));
                });
            }
            if let Some(e) = &self.ely_error {
                ui.colored_label(crate::theme::BAD, e);
            }
            ui.small(tr("Без входа используется офлайн-ник ниже. Аккаунты TLauncher не поддерживаются: у него нет открытого входа для сторонних лаунчеров."));
        }
        });
        ui.add_space(6.0);
    }

    fn ui_settings_fields(&mut self, ui: &mut egui::Ui) {
        let mut accent = crate::theme::parse_color(&self.cfg_draft.accent_color)
            .unwrap_or(crate::theme::DEFAULT_ACCENT);
        let mut appearance_changed = false;
        let mut background_apply = false;
        let mut background_reset = false;
        let mut background_color_apply = false;
        let mut background_color = crate::theme::parse_color(&self.cfg_draft.background_color)
            .unwrap_or_else(|| if self.cfg_draft.theme_mode == "light" {
                egui::Color32::from_rgb(235, 239, 246)
            } else {
                egui::Color32::from_rgb(24, 29, 39)
            });
        section(ui, "appearance", tr("Внешний вид"), true, |ui| {
            ui.label(tr("Тема"));
            ui.horizontal(|ui| {
                appearance_changed |= ui.selectable_value(&mut self.cfg_draft.theme_mode, "dark".to_string(), tr("Тёмная")).changed();
                appearance_changed |= ui.selectable_value(&mut self.cfg_draft.theme_mode, "light".to_string(), tr("Светлая")).changed();
            });
            ui.end_row();

            ui.label(tr("Цвет акцента"));
            ui.horizontal_wrapped(|ui| {
                for (name, hex) in [
                    ("Оранжевый", "#E07038"),
                    ("Синий", "#4C91D2"),
                    ("Фиолетовый", "#9876D7"),
                    ("Бирюзовый", "#35A99A"),
                    ("Розовый", "#D76B91"),
                ] {
                    let color = crate::theme::parse_color(hex).unwrap_or(crate::theme::DEFAULT_ACCENT);
                    if ui.add(egui::Button::new("  ").fill(color).min_size(egui::vec2(25.0, 22.0)))
                        .on_hover_text(tr(name))
                        .clicked()
                    {
                        accent = color;
                        appearance_changed = true;
                    }
                }
                appearance_changed |= ui.color_edit_button_srgba(&mut accent).changed();
            });
            ui.end_row();

            ui.label(tr("Фоновое изображение"));
            ui.vertical(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.background_image)
                    .hint_text(tr("Полный путь к PNG, JPG или WebP"))
                    .desired_width(360.0));
                ui.weak(tr("Можно перетащить изображение на окно лаунчера или указать путь."));
                ui.horizontal_wrapped(|ui| {
                    if ui.button(tr("Применить изображение")).clicked() { background_apply = true; }
                    if ui.button(tr("Сбросить фон")).clicked() { background_reset = true; background_apply = true; }
                });
                ui.add_space(8.0);
                ui.label(tr("Однотонный цвет фона"));
                ui.horizontal_wrapped(|ui| {
                    for hex in ["#171D29", "#233149", "#29213B", "#18362F", "#3A222C", "#E9EDF4"] {
                        let color = crate::theme::parse_color(hex).unwrap();
                        let selected = self.cfg_draft.background_color.eq_ignore_ascii_case(hex)
                            && self.cfg_draft.background_image.trim().is_empty();
                        let button = egui::Button::new(if selected { "●" } else { " " })
                            .fill(color)
                            .stroke(if selected { egui::Stroke::new(2.0, crate::theme::accent()) } else { ui.visuals().widgets.noninteractive.bg_stroke })
                            .min_size(egui::vec2(30.0, 25.0));
                        if ui.add(button).on_hover_text(hex).clicked() {
                            background_color = color;
                            background_color_apply = true;
                        }
                    }
                    if ui.color_edit_button_srgba(&mut background_color).changed() {
                        background_color_apply = true;
                    }
                });
                if ui.button(tr("Применить цвет")).clicked() {
                    background_color_apply = true;
                }
            });
            ui.end_row();

            ui.label(tr("Плотность интерфейса"));
            ui.horizontal(|ui| {
                appearance_changed |= ui.selectable_value(&mut self.cfg_draft.ui_density, "comfortable".to_string(), tr("Обычная")).changed();
                appearance_changed |= ui.selectable_value(&mut self.cfg_draft.ui_density, "compact".to_string(), tr("Компактная")).changed();
            });
            ui.end_row();
        });
        if appearance_changed {
            self.cfg_draft.accent_color = crate::theme::color_to_hex(accent);
            crate::theme::apply(ui.ctx(), &self.cfg_draft);
        }
        if background_apply {
            if background_reset {
                self.cfg_draft.background_image.clear();
                self.cfg_draft.background_color.clear();
                self.core.config.background_image.clear();
                self.core.config.background_color.clear();
                self.background_texture = None;
            } else {
                let next_texture = crate::app::load_background_texture(ui.ctx(), &self.cfg_draft.background_image);
                if self.cfg_draft.background_image.trim().is_empty() {
                    self.background_texture = None;
                } else if let Some(texture) = next_texture {
                    self.background_texture = Some(texture);
                    self.cfg_draft.background_color.clear();
                    self.core.config.background_color.clear();
                } else {
                    self.status = tr("Не удалось загрузить фон. Проверьте путь, формат и размер файла (до 25 МБ).").to_string();
                }
            }
            ui.ctx().request_repaint();
        }
        if background_color_apply {
            self.cfg_draft.background_image.clear();
            self.cfg_draft.background_color = crate::theme::color_to_hex(background_color);
            self.core.config.background_image.clear();
            self.core.config.background_color = self.cfg_draft.background_color.clone();
            self.background_texture = None;
            ui.ctx().request_repaint();
        }
        ui.small(tr("Можно выбрать изображение или однотонный цвет. После применения нажмите «Сохранить» внизу страницы."));

        section(ui, "general", tr("Основное"), true, |ui| {
            ui.label("Язык интерфейса / Language");
            ui.horizontal(|ui| {
                let mut ch = ui.selectable_value(&mut self.cfg_draft.language, "ru".to_string(), "Русский").changed();
                ch |= ui.selectable_value(&mut self.cfg_draft.language, "en".to_string(), "English").changed();
                if ch {
                    crate::i18n::set_lang(&self.cfg_draft.language);
                }
            });
            ui.end_row();

            ui.label(tr("Ник (офлайн-профиль)"));
            ui.text_edit_singleline(&mut self.cfg_draft.username);
            ui.end_row();
        });
        section(ui, "game", tr("Игра"), true, |ui| {
            ui.label(tr("Память по умолчанию, МБ"));
            ui.add(egui::Slider::new(&mut self.cfg_draft.default_memory_mb, 1024..=self.max_mem.max(2048)).step_by(512.0));
            ui.end_row();

            ui.label(tr("JVM-аргументы по умолчанию"));
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.default_jvm_args).desired_width(300.0));
            ui.end_row();

            ui.label(tr("Путь к Java"));
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.java_path).hint_text(tr("пусто = подобрать/скачать автоматически")).desired_width(300.0));
            ui.end_row();

            ui.label(tr("Параллельных загрузок"));
            ui.add(egui::Slider::new(&mut self.cfg_draft.download_concurrency, 1..=32));
            ui.end_row();
        });
        section(ui, "ai", tr("Перевод и ИИ"), false, |ui| {
            ui.label(tr("Свой ключ Gemini (необязательно)"));
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.gemini_api_key).password(true).hint_text(tr("пусто = встроенный ключ")).desired_width(300.0));
            ui.end_row();

            ui.label(tr("Модель Gemini"));
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.gemini_model).desired_width(300.0));
            ui.end_row();

            ui.label(tr("Запасной ИИ: ключ"));
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.ai_key).password(true).hint_text(tr("если Gemini не отвечает (необязательно)")).desired_width(300.0));
            ui.end_row();

            ui.label(tr("Запасной ИИ: адрес"));
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.ai_url).desired_width(300.0));
            ui.end_row();

            ui.label(tr("Запасной ИИ: модель"));
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.ai_model).desired_width(300.0));
            ui.end_row();
        });
        section(ui, "author", tr("Для авторов сборок"), false, |ui| {
            ui.label(tr("Имя автора (для публикации сборок)"));
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.packs_author).desired_width(300.0));
            ui.end_row();

            ui.label(tr("Токен GitHub автора"));
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.packs_token).password(true).hint_text(tr("только для публикации сборок")).desired_width(300.0));
            ui.end_row();
        });
    }

    pub fn ui_settings(&mut self, ui: &mut egui::Ui) {
        self.ui_account(ui);
        self.ui_settings_fields(ui);
        ui.horizontal(|ui| {
            let can = self.busy == 0 && !self.core.config.curseforge_key().is_empty();
            if ui.add_enabled(can, egui::Button::new(tr("Проверить ключ CurseForge"))).clicked() {
                self.begin(tr("Проверка ключа CurseForge"));
                let (http, key, n) = (self.core.http.clone(), self.core.config.curseforge_key(), self.notifier());
                self.rt.spawn(async move {
                    let res = ferrum_core::store::curseforge::check_key(&http, &key).await.map_err(|e| format!("{e:#}"));
                    n.send(Msg::KeyChecked(res));
                });
            }
            match &self.key_status {
                Some(Ok(())) => {
                    ui.colored_label(crate::theme::OK, tr("Ключ принят — CurseForge доступен"));
                }
                Some(Err(e)) => {
                    ui.colored_label(crate::theme::BAD, e);
                }
                None => {}
            }
        });
        // проверяются значения из полей, даже ещё не сохранённые
        let d = &self.cfg_draft;
        let ai = ferrum_core::translate::Backup { url: d.ai_url.trim().into(), model: d.ai_model.trim().into(), key: d.ai_key.trim().into() };
        if ui.add_enabled(self.busy == 0 && ai.ready(), egui::Button::new(tr("Проверить запасной ИИ"))).clicked() {
            self.begin(tr("Проверка запасного ИИ"));
            let (http, n) = (self.core.http.clone(), self.notifier());
            self.rt.spawn(async move {
                let res = match ai.chat(&http, "Reply with one word: OK").await {
                    Ok(_) => Ok(tr("Запасной ИИ работает")),
                    Err(e) => Err(format!("{e:#}")),
                };
                n.send(Msg::TaskFinished(res));
            });
        }
        ui.separator();
        ui.label(tr("Сеть и скорость загрузки"));
        ui.horizontal(|ui| {
            ui.label(tr("Прокси:"));
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.proxy_url).hint_text("socks5://127.0.0.1:1080 / http://host:port").desired_width(300.0));
        });
        ui.small(tr("Прокси применяется ко всем загрузкам лаунчера после перезапуска. Пусто — без прокси."));
        ui.horizontal(|ui| {
            ui.label(tr("Зеркало BMCLAPI (Mojang, Forge, Fabric):"));
            egui::ComboBox::from_id_salt("mirror_mode")
                .selected_text(match self.cfg_draft.mirror_mode.as_str() {
                    "off" => tr("выключено"),
                    "prefer" => tr("сначала зеркало"),
                    _ => tr("если основной сервер не отвечает"),
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.cfg_draft.mirror_mode, "off".to_string(), tr("выключено"));
                    ui.selectable_value(&mut self.cfg_draft.mirror_mode, "fallback".to_string(), tr("если основной сервер не отвечает"));
                    ui.selectable_value(&mut self.cfg_draft.mirror_mode, "prefer".to_string(), tr("сначала зеркало"));
                });
        });
        ui.small(tr("Зеркало в Китае может быть быстрее, если основные серверы Mojang медленные. Моды с Modrinth и CurseForge зеркалом не скачиваются."));
        ui.checkbox(&mut self.cfg_draft.share_options, tr("Общие настройки игры для всех сборок (графика, управление, язык Minecraft)"));
        ui.small(tr("Настройки из последней закрытой игры сохраняются и подставляются в новые сборки. К уже созданной сборке их можно применить кнопкой в её настройках."));
        ui.checkbox(&mut self.cfg_draft.server_autorestart, tr("Перезапускать сервер после падения (не больше 3 раз за 10 минут)"));
        ui.checkbox(&mut self.cfg_draft.auto_backup, tr("Делать резервную копию миров перед запуском и после закрытия игры, перед запуском сервера (если миры менялись)"));
        if self.cfg_draft.auto_backup {
            ui.horizontal(|ui| {
                ui.label(tr("Хранить копий (на каждую сборку/сервер)"));
                ui.add(egui::Slider::new(&mut self.cfg_draft.backup_keep, 1..=30));
            });
        }
        ui.checkbox(&mut self.cfg_draft.minimize_on_game, tr("Убирать лаунчер на время игры: в трей на Windows, иначе сворачивать (вернётся, когда игра закроется)"));
        ui.checkbox(&mut self.cfg_draft.check_updates, tr("Проверять обновления лаунчера при запуске (без интернета пропускается)"));
        ui.checkbox(&mut self.cfg_draft.show_snapshots, tr("Показывать снапшоты в списке версий (применится после перезапуска)"));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(tr("Сохранить")).clicked() {
                self.core.config = self.cfg_draft.clone();
                crate::theme::apply(ui.ctx(), &self.cfg_draft);
                ferrum_core::http::set_mirror_mode(&self.cfg_draft.mirror_mode);
                self.clear_store_results();
                match self.core.config.save(&self.core.paths) {
                    Ok(()) => self.status = tr("Настройки сохранены"),
                    Err(e) => self.status = tf!("Не удалось сохранить: {}", format!("{:#}", e)),
                }
            }
            if ui.button(tr("Собрать отчёт для разработчика")).clicked() {
                let inst = self.selected_instance().cloned();
                self.make_report(inst);
            }
            if ui.button(tr("Папка данных лаунчера")).clicked() {
                open_path(&self.core.paths.root);
            }
        });
        ui.add_space(8.0);
        ui.weak(tf!("Данные: {}", self.core.paths.root.display()));
        ui.weak(tr("Вход через Microsoft не поддерживается: доступны вход через Ely.by и офлайн-ник (для локальных серверов и LAN)."));
    }
}
