//! Tray menu and notification text, picked from the Windows display language.
//! The menu names must match `menu` in docs/tutorial.html, which tells people what to click.
//! Config error details stay in English: they quote config syntax.

use std::sync::OnceLock;
use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

pub struct Strings {
    pub pause: &'static str,
    pub edit: &'static str,
    pub folder: &'static str,
    pub reload: &'static str,
    pub guide: &'static str,
    pub autostart: &'static str,
    pub quit: &'static str,
    /// Tray tooltip; `{n}` is the number of shortcuts.
    pub tip_count: &'static str,
    pub tip_paused: &'static str,
    pub reloaded_title: &'static str,
    /// `{n}` is the number of shortcuts.
    pub reloaded_body: &'static str,
    pub config_error_title: &'static str,
    pub running_title: &'static str,
    pub running_body: &'static str,
    pub welcome_body: &'static str,
    pub guide_missing_title: &'static str,
    pub guide_missing_body: &'static str,
    pub autostart_error: &'static str,
}

const EN: Strings = Strings {
    pause: "Pause",
    edit: "Edit shortcuts…",
    folder: "Open config folder",
    reload: "Reload",
    guide: "Getting started",
    autostart: "Start with Windows",
    quit: "Quit",
    tip_count: "Glyphkey: {n} shortcuts",
    tip_paused: "Glyphkey: paused",
    reloaded_title: "Shortcuts reloaded",
    reloaded_body: "Shortcuts active: {n}",
    config_error_title: "Config error: kept the previous shortcuts",
    running_title: "Glyphkey is running",
    running_body: "Click the tray icon for options.",
    welcome_body: "Try Right Alt + - in any text field. Click the tray icon for options.",
    guide_missing_title: "Guide not found",
    guide_missing_body: "tutorial.html is missing next to glyphkey.exe.",
    autostart_error: "Couldn't change autostart",
};

const UK: Strings = Strings {
    pause: "Пауза",
    edit: "Редагувати комбінації…",
    folder: "Відкрити папку з конфігом",
    reload: "Перечитати",
    guide: "Як користуватись",
    autostart: "Запускати з Windows",
    quit: "Вийти",
    tip_count: "Glyphkey: комбінацій {n}",
    tip_paused: "Glyphkey: на паузі",
    reloaded_title: "Комбінації оновлено",
    reloaded_body: "Активних комбінацій: {n}",
    config_error_title: "Помилка в конфігу, лишив старі комбінації",
    running_title: "Glyphkey працює",
    running_body: "Клікни по іконці в треї, там усі налаштування",
    welcome_body: "Спробуй Right Alt + - в будь-якому тексті. Налаштування по кліку на іконку в треї",
    guide_missing_title: "Гайд не знайдено",
    guide_missing_body: "Поруч з glyphkey.exe нема tutorial.html",
    autostart_error: "Не вийшло змінити автозапуск",
};

const ES: Strings = Strings {
    pause: "Pausar",
    edit: "Editar atajos…",
    folder: "Abrir carpeta de configuración",
    reload: "Recargar",
    guide: "Primeros pasos",
    autostart: "Iniciar con Windows",
    quit: "Salir",
    tip_count: "Glyphkey: {n} atajos",
    tip_paused: "Glyphkey: en pausa",
    reloaded_title: "Atajos recargados",
    reloaded_body: "Atajos activos: {n}",
    config_error_title: "Error en la configuración: se mantienen los atajos anteriores",
    running_title: "Glyphkey está en marcha",
    running_body: "Haz clic en el icono de la bandeja para ver las opciones.",
    welcome_body: "Prueba Alt Der + - en cualquier campo de texto. Haz clic en el icono de la bandeja para ver las opciones.",
    guide_missing_title: "No se encuentra la guía",
    guide_missing_body: "Falta tutorial.html junto a glyphkey.exe.",
    autostart_error: "No se pudo cambiar el inicio automático",
};

const PT: Strings = Strings {
    pause: "Pausar",
    edit: "Editar atalhos…",
    folder: "Abrir pasta de configuração",
    reload: "Recarregar",
    guide: "Primeiros passos",
    autostart: "Iniciar com o Windows",
    quit: "Sair",
    tip_count: "Glyphkey: {n} atalhos",
    tip_paused: "Glyphkey: pausado",
    reloaded_title: "Atalhos recarregados",
    reloaded_body: "Atalhos ativos: {n}",
    config_error_title: "Erro na configuração: os atalhos anteriores foram mantidos",
    running_title: "O Glyphkey está rodando",
    running_body: "Clique no ícone da bandeja para ver as opções.",
    welcome_body: "Experimente Alt Dir + - em qualquer campo de texto. Clique no ícone da bandeja para ver as opções.",
    guide_missing_title: "Guia não encontrado",
    guide_missing_body: "O arquivo tutorial.html não está ao lado do glyphkey.exe.",
    autostart_error: "Não foi possível alterar a inicialização automática",
};

const FR: Strings = Strings {
    pause: "Pause",
    edit: "Modifier les raccourcis…",
    folder: "Ouvrir le dossier de configuration",
    reload: "Recharger",
    guide: "Prise en main",
    autostart: "Lancer au démarrage de Windows",
    quit: "Quitter",
    tip_count: "Glyphkey : {n} raccourcis",
    tip_paused: "Glyphkey : en pause",
    reloaded_title: "Raccourcis rechargés",
    reloaded_body: "Raccourcis actifs : {n}",
    config_error_title: "Erreur de configuration : raccourcis précédents conservés",
    running_title: "Glyphkey est lancé",
    running_body: "Cliquez sur l’icône de la zone de notification pour les options.",
    welcome_body: "Essayez Alt Gr + - dans n’importe quel champ de texte. Cliquez sur l’icône pour les options.",
    guide_missing_title: "Guide introuvable",
    guide_missing_body: "tutorial.html est absent à côté de glyphkey.exe.",
    autostart_error: "Impossible de modifier le lancement automatique",
};

const DE: Strings = Strings {
    pause: "Pause",
    edit: "Tastenkürzel bearbeiten…",
    folder: "Konfigurationsordner öffnen",
    reload: "Neu laden",
    guide: "Erste Schritte",
    autostart: "Mit Windows starten",
    quit: "Beenden",
    tip_count: "Glyphkey: {n} Kürzel",
    tip_paused: "Glyphkey: pausiert",
    reloaded_title: "Kürzel neu geladen",
    reloaded_body: "Aktive Kürzel: {n}",
    config_error_title: "Fehler in der Konfiguration: bisherige Kürzel bleiben aktiv",
    running_title: "Glyphkey läuft",
    running_body: "Klicke auf das Symbol im Infobereich für die Optionen.",
    welcome_body: "Probiere Alt Gr + - in einem beliebigen Textfeld. Klicke auf das Symbol im Infobereich für die Optionen.",
    guide_missing_title: "Anleitung nicht gefunden",
    guide_missing_body: "tutorial.html fehlt neben glyphkey.exe.",
    autostart_error: "Autostart konnte nicht geändert werden",
};

const PL: Strings = Strings {
    pause: "Wstrzymaj",
    edit: "Edytuj skróty…",
    folder: "Otwórz folder konfiguracji",
    reload: "Wczytaj ponownie",
    guide: "Pierwsze kroki",
    autostart: "Uruchamiaj z Windows",
    quit: "Zakończ",
    tip_count: "Glyphkey: skróty: {n}",
    tip_paused: "Glyphkey: wstrzymany",
    reloaded_title: "Skróty wczytane ponownie",
    reloaded_body: "Aktywne skróty: {n}",
    config_error_title: "Błąd w konfiguracji: zostawiono poprzednie skróty",
    running_title: "Glyphkey działa",
    running_body: "Kliknij ikonę w zasobniku, aby zobaczyć opcje.",
    welcome_body: "Spróbuj Prawy Alt + - w dowolnym polu tekstowym. Kliknij ikonę w zasobniku, aby zobaczyć opcje.",
    guide_missing_title: "Nie znaleziono przewodnika",
    guide_missing_body: "Brak pliku tutorial.html obok glyphkey.exe.",
    autostart_error: "Nie udało się zmienić autostartu",
};

/// Primary language id (the low 10 bits of a LANGID) → strings.
fn for_language(primary: u16) -> &'static Strings {
    match primary {
        0x22 => &UK,
        0x0A => &ES,
        0x16 => &PT,
        0x0C => &FR,
        0x07 => &DE,
        0x15 => &PL,
        _ => &EN,
    }
}

pub fn tr() -> &'static Strings {
    static CURRENT: OnceLock<&'static Strings> = OnceLock::new();
    CURRENT.get_or_init(|| for_language(unsafe { GetUserDefaultUILanguage() } & 0x3FF))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages() {
        assert_eq!(for_language(0x22).quit, "Вийти"); // uk-UA
        assert_eq!(for_language(0x0A).quit, "Salir"); // es-*
        assert_eq!(for_language(0x16).quit, "Sair"); // pt-*
        assert_eq!(for_language(0x09).quit, "Quit"); // en-*
        assert_eq!(for_language(0x11).quit, "Quit"); // ja-JP falls back to English
    }

    #[test]
    fn placeholders() {
        for s in [&EN, &UK, &ES, &PT, &FR, &DE, &PL] {
            assert!(s.tip_count.contains("{n}") && s.reloaded_body.contains("{n}"));
            assert!(s.tip_count.chars().count() < 64); // fits NOTIFYICONDATAW.szTip with room
        }
    }
}
