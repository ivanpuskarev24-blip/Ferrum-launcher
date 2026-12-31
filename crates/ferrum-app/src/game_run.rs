//! Запуск игры и всё, что происходит, пока она идёт: лог — в интерфейс, открытый «для сети» мир — друзьям.
use crate::app::{App, Msg, Notifier};
use crate::i18n::tr;
use ferrum_core::instance::Instance;
use ferrum_core::net::join::{self, Session};
use ferrum_core::net::lan::{self, LanEvent, LanWatch};
use ferrum_core::net::share::{HostLink, Owner, Share, ShareSlot};
use ferrum_core::play::Core;
use ferrum_core::progress::SharedProgress;
use ferrum_core::tf;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// Всё, что нужно фоновой задаче с игрой.
struct GameRun {
    core: Core,
    n: Notifier,
    progress: SharedProgress,
    share: ShareSlot,
}

impl App {
    fn game_task(&self) -> GameRun {
        GameRun { core: self.core.clone(), n: self.notifier(), progress: self.progress.clone(), share: self.share.clone() }
    }

    /// «Играть»: выбранная сборка.
    pub fn start_game(&mut self, inst: Instance) {
        self.begin(tr("Запуск игры"));
        let run = self.game_task();
        self.rt.spawn(async move { run.play(inst, None).await });
    }

    /// Можно ли сейчас начинать «Играть вместе».
    pub fn can_join(&self) -> bool {
        self.busy == 0 && self.game_running.is_none()
    }

    /// «Играть вместе»: поставить такую же сборку, как у друга, запустить и сразу зайти в его мир.
    /// `friend` — ключ друга из списка; `None` — вход по коду (`code`).
    pub fn play_together(&mut self, link: Option<HostLink>, friend: Option<String>, code: String) {
        if !self.can_join() {
            return;
        }
        self.begin(tr("Подключение к другу"));
        self.join_error = None;
        let run = self.game_task();
        self.rt.spawn(async move {
            let session = async {
                let link = match link {
                    Some(l) => l,
                    None => join::link_by_code(&code).await?,
                };
                let (account, notice) = run.core.launch_account().await;
                let mut s = join::open_session(&run.core, link, friend.as_deref(), account, &run.progress).await?;
                if let Some(n) = notice {
                    s.note = format!("{} · {n}", s.note);
                }
                anyhow::Ok(s)
            }
            .await;
            match session {
                Ok(s) => run.play(s.instance.clone(), Some(s)).await,
                Err(e) => run.n.send(Msg::JoinFailed(format!("{e:#}"))),
            }
        });
    }
}

impl GameRun {
    async fn play(self, inst: Instance, session: Option<Session>) {
        let GameRun { core, n, progress: p, share } = self;
        if core.config.auto_backup {
            p.set_label(&tr("Резервная копия миров"));
            let dest = ferrum_core::backup::backups_dir(&core.paths, &format!("inst-{}", inst.id));
            let sources = ferrum_core::backup::instance_sources(&core.paths, &inst.id);
            let keep = core.config.backup_keep.max(1) as usize;
            let _ = tokio::task::spawn_blocking(move || ferrum_core::backup::auto_backup(&dest, &sources, keep)).await;
        }
        let (account, notice) = match &session {
            Some(s) => (s.account.clone(), None),
            None => core.launch_account().await,
        };
        let address = session.as_ref().map(|s| (s.server.ip().to_string(), s.server.port()));
        let server = address.as_ref().map(|(host, port)| (host.as_str(), *port));
        match core.launch_with(&inst, &account, server, &p).await {
            Ok((mut proc, cmd)) => {
                // токен Ely.by скрывается в показываемой командной строке
                n.send(Msg::GameStarted { id: inst.id.clone(), cmdline: cmd.display_redacted(&account.access_token) });
                let warns = {
                    let (c, i) = (core.clone(), inst.clone());
                    tokio::task::spawn_blocking(move || c.preflight(&i)).await.unwrap_or_default()
                };
                for w in warns {
                    n.send(Msg::GameLine(format!("[Ferrum] ⚠ {w}")));
                }
                if let Some(nt) = notice.or_else(|| session.as_ref().map(|s| s.note.clone())) {
                    n.send(Msg::GameLine(format!("[Ferrum] {nt}")));
                }

                // свой мир, открытый «для сети», показываем друзьям (в гостях открывать нечего)
                let sharing = session.is_none() && core.config.share_worlds;
                let mut watch_lan = LanWatch::default();
                let (beacon_tx, mut beacons) = mpsc::unbounded_channel();
                let (beacon_stop, stop_rx) = watch::channel(false);
                if sharing {
                    // запасной способ узнать порт: если моды меняют формат лога, его выдаст LAN-маячок
                    tokio::spawn(lan::listen(beacon_tx, stop_rx));
                }
                let mut tick = tokio::time::interval(Duration::from_secs(2));
                let mut cleaner = ferrum_core::logclean::LogCleaner::default();
                let mut tracker = ferrum_core::stats::Tracker::start(&core.paths, &inst);
                let code;
                loop {
                    let event = tokio::select! {
                        l = proc.lines.recv() => match l {
                            Some(l) => cleaner.feed(&l).and_then(|l| {
                                let event = watch_lan.on_line(&l);
                                n.send(Msg::GameLine(l));
                                event
                            }),
                            None => {
                                code = proc.child.wait().await.ok().and_then(|s| s.code());
                                break;
                            }
                        },
                        s = proc.child.wait() => {
                            code = s.ok().and_then(|s| s.code());
                            while let Ok(l) = proc.lines.try_recv() {
                                if let Some(l) = cleaner.feed(&l) {
                                    n.send(Msg::GameLine(l));
                                }
                            }
                            break;
                        }
                        Some(w) = beacons.recv() => lan::is_own_beacon(&w, &account.username).then(|| watch_lan.on_beacon(w.port)).flatten(),
                        _ = tick.tick() => {
                            tracker.beat();
                            watch_lan.tick()
                        }
                    };
                    match event {
                        Some(LanEvent::Opened(port)) if sharing => {
                            let (paths, i, nick) = (core.paths.clone(), inst.clone(), account.username.clone());
                            if let Ok(world) = tokio::task::spawn_blocking(move || Share::of_instance(&paths, &i, &nick, port)).await {
                                let mods = world.mods();
                                share.set(Owner::Game, Some(world));
                                n.send(Msg::GameLine(format!("[Ferrum] {}", tf!("Мир открыт для друзей (модов: {}). У них во вкладке «Друзья» появится «Играть вместе»", mods))));
                            }
                        }
                        Some(LanEvent::Closed) if sharing => {
                            share.set(Owner::Game, None);
                            n.send(Msg::GameLine(format!("[Ferrum] {}", tr("Мир для друзей закрыт"))));
                        }
                        _ => {}
                    }
                }
                tracker.finish(code != Some(0));
                let _ = beacon_stop.send(true);
                share.set(Owner::Game, None);
                n.send(Msg::GameExited { id: inst.id.clone(), code });
            }
            Err(e) => n.send(Msg::TaskFinished(Err(format!("{e:#}")))),
        }
        if let Some(s) = session {
            s.close().await;
        }
    }
}
