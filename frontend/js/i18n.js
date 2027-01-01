// i18n.js — PL/EN dictionaries and DOM application (T1, 0.2.0).
//
// t(key, vars) resolves against the active language, falling back to EN and
// then to the key itself (never renders undefined). applyI18n() re-scans
// [data-i18n] (textContent), [data-i18n-title] (title) and
// [data-i18n-placeholder] (placeholder) and re-applies every translation —
// called on boot and on every settings:changed so a language switch re-renders
// chrome immediately (Review Focus #9). Language resolution: the explicit
// Settings.language ("pl"/"en"); None follows navigator.language.
const DICT = {
  en: {
    'common.cancel': 'Cancel',
    'common.save': 'Save',
    'common.edit': 'Edit',
    'common.delete': 'Delete',
    'common.name': 'Name',
    'common.type': 'Type',
    'common.host': 'Host',
    'common.port': 'Port',
    'common.user': 'User',
    'common.password': 'Password',
    'common.remove': 'Remove',
    'common.session': 'Session',

    'settings.title': 'Settings',
    'settings.theme': 'UI theme',
    'settings.scheme': 'Color scheme',
    'settings.preview': 'Scheme preview',
    'settings.fontsize': 'Font size',
    // 0.6.2: file-panel + session-list text size (Marek: too small on
    // 2560x1440 / 125% laptops). Terminal font stays on 'settings.fontsize'.
    'settings.panelFontSize': 'Panel text size',
    'settings.panelFontSizeHint': 'File panel and session list. Ctrl+scroll over the panel works too.',
    'settings.fontfamily': 'Font family',
    'settings.fontfamily.system': 'System',
    'settings.fontfamily.dejavu': 'DejaVu Sans Mono',
    'settings.fontfamily.cascadia': 'Cascadia',
    'settings.fontfamily.generic': 'Generic monospace',
    'settings.scrollback': 'Scrollback (lines)',
    'settings.apply': 'Apply',
    'settings.restore': 'Restore tabs on startup',
    'settings.followCwd': 'Follow terminal cd',
    'settings.followCwdHint': "The file panel follows the shell's directory.",
    'settings.language': 'Language',
    'settings.version': 'Version',
    'settings.tab.appearance': 'Appearance',
    'settings.tab.general': 'General',

    'empty.guidance': 'No sessions open — start a new one or import existing.',
    'empty.newsession': 'New session',

    'lang.system': 'System',
    'lang.pl': 'Polski',
    'lang.en': 'English',

    'qc.title': 'Quick connect',
    'qc.hint': 'user@host[:port]  or  host[:port]',
    'qc.connect': 'Connect',
    'qc.connectTo': 'Connect to {host}',
    'qc.username': 'username',

    'sidebar.recents': '★ RECENTS',
    'sidebar.duplicate': 'Duplicate',
    'sidebar.copyName': '{name} (copy)',
    'sidebar.search': 'Search sessions…',
    'sidebar.noMatches': 'No matches',

    'import.title': 'Import sessions',
    'import.apply': 'Import',
    'import.empty': 'Nothing to import',
    'import.duplicate': 'duplicate',
    'cfg.exportTitle': 'Export configuration',
    'cfg.includeSecrets': 'Include passwords',
    'cfg.export': 'Export',
    'cfg.importTitle': 'Import configuration',
    'cfg.applySettings': 'Apply settings as well',

    'dialog.newTitle': 'New session',
    'dialog.editTitle': 'Edit session: {name}',
    'dialog.createOpen': 'Create & Open',
    'dialog.shell': 'Shell (optional)',
    'dialog.auth': 'Auth',
    'dialog.keypath': 'Key path',
    'dialog.keypassphrase': 'Key passphrase',
    'dialog.jumphost': 'Jump host (user@host[:port])',
    'dialog.forwards': 'Port forwarding',
    'dialog.addForward': '+ Add forwarding',
    'dialog.agent': 'Use ssh-agent',
    'fw.local': 'L (local)',
    'fw.remote': 'R (remote)',
    'fw.dynamic': 'D (SOCKS)',
    'fw.bindport': 'Local port',
    'fw.desthost': 'Dest host',
    'fw.destport': 'Dest port',
    'dialog.device': 'Device',
    'dialog.baud': 'Baud',
    'dialog.databits': 'Data bits',
    'dialog.parity': 'Parity',
    'dialog.stopbits': 'Stop bits',
    'dialog.domain': 'Domain',
    'dialog.width': 'Width',
    'dialog.height': 'Height',

    'auth.password': 'Password',
    'auth.keyfile': 'Key file',
    'auth.interactive': 'Interactive (keyboard-interactive)',

    'type.ssh': 'SSH',
    'type.local': 'LOCAL',
    'type.telnet': 'TELNET',
    'type.serial': 'SERIAL',
    'type.rdp': 'RDP',

    'label.terminal': 'Terminal',
    'label.local': 'Local',
    'label.rdp': 'RDP {host}',

    'status.noPane': 'no pane',
    'status.localShell': 'local shell',
    'status.theme': 'theme: {name}',
    'status.connected': 'Connected',
    'status.reconnecting': 'Reconnecting…',
    'status.down': 'Connection lost',

    'tip.quickconnect': 'Quick connect (Ctrl+K)',
    'tip.newsession': 'New session',
    'tip.import': 'Import sessions',
    'tip.exportcfg': 'Export config',
    'tip.cfgimport': 'Import config',
    'tip.settings': 'Settings',
    // 0.6.2: resize handles (role=separator; aria-label via title).
    'tip.resizeSidebar': 'Resize session list',
    'tip.resizeFiles': 'Resize file panel',
    'tip.upload': 'Upload file',
    'tip.mkdir': 'New folder',
    'tip.rename': 'Rename…',
    'tip.newtab': 'New tab (Ctrl+T)',
    'tip.files': 'Files',
    'tip.broadcast': 'Broadcast input to panes',

    'sftp.title': 'Files',
    'sftp.empty': 'empty directory',
    'sftp.connecting': 'Connecting SFTP {user}@{host}…',
    'sftp.error': 'SFTP: {error}',
    'sftp.loading': 'Loading…',
    'sftp.count': 'Items: {n}',
    'sftp.downloading': 'Downloading {name}…',
    'sftp.saved': 'Saved to {dir}',
    'sftp.downloadError': 'Download: {error}',
    'sftp.uploading': 'Uploading {name}…',
    'sftp.uploaded': 'Uploaded {name}',
    'sftp.uploadError': 'Upload: {error}',
    'sftp.downloadN': 'Download ({n})',
    'sftp.cancel': 'Cancel',
    // T3 (0.6.0): mkdir/rename flows + replace confirmation (N3).
    'sftp.mkdir': 'New folder',
    'sftp.newFolderPrompt': 'Folder name:',
    'sftp.rename': 'Rename…',
    'sftp.renamePrompt': 'New name:',
    'sftp.replaceConfirm': '"{name}" already exists. Replace it?',
    'sftp.replaceBtn': 'Replace',
    'sftp.badName': 'Invalid name: {reason}',
    'sftp.badReason.empty': 'empty',
    'sftp.badReason.dot': '"." and ".." are not allowed',
    'sftp.badReason.slash': 'cannot contain "/"',
    // T4 (0.6.0): context menu + delete confirmation + properties modal.
    // deleteMany avoids count-noun grammar entirely (the i18n engine has no
    // plural rules); keepBtn/replaceBtn-style specific labels per skill.
    'sftp.properties': 'Properties…',
    'sftp.download': 'Download',
    'sftp.deleteConfirmTitle': 'Delete "{name}"?',
    'sftp.deleteDirSuffix': 'and all of its contents',
    'sftp.deleteMany': 'Delete {n} items?',
    'sftp.keepBtn': 'Keep',
    'sftp.size': 'Size',
    'sftp.modified': 'Modified',
    'sftp.permissions': 'Permissions',
    'sftp.owner': 'Owner',
    'sftp.group': 'Group',
    'sftp.other': 'Other',
    'sftp.chmodDone': 'Permissions set to {mode}',
    // T5 (0.6.0): OS→panel drag & drop. The counts sit in parentheses after
    // the noun so no grammar rules (plural forms) are needed in either
    // language — same pattern as sftp.downloadN / sftp.deleteMany.
    'sftp.dropHere': 'Drop files to upload',
    'sftp.uploadFolder': 'Upload files ({files}) in folders ({folders})?',
    // T7 (0.6.0): remote file editor. {size} carries the raw byte count
    // parsed from the server's "file too large" error.
    'sftp.notUtf8': 'This file is not UTF-8 — editing would damage its characters.',
    'sftp.binary': 'This file looks binary — the editor opens text files only.',
    'sftp.tooLarge': 'File too large to edit ({size} bytes).',
    'sftp.overwrite': 'Overwrite the remote file?',
    'sftp.overwriteBody': 'The file changed on the server since you opened it. Saving replaces it with your version.',
    'sftp.overwriteBtn': 'Overwrite',
    'sftp.discard': 'Discard unsaved changes?',
    'sftp.discardBody': 'Your edits will be lost.',
    'sftp.discardBtn': 'Discard',

    'term.hostkeyChanged': 'Changed host key',
    'term.hostkeyUnknown': 'Unknown host key',
    'term.hostkeyChangedBody':
      'The host key for {host} has CHANGED!\nStored:   {stored}\nPresented: {presented}\n\nAccept the new key?',
    'term.hostkeyUnknownBody':
      'Unknown host key for {host} — fingerprint {fingerprint}. Accept?',
    'term.reject': 'Reject',
    'term.accept': 'Accept',
    'term.authRequired': 'Authentication required',
    'term.answer': 'Answer:',
    'term.submit': 'Submit',
    'term.exited': 'exited',
    'term.reconnect': 'Reconnect',
    'term.previousSession': 'previous session',
    'term.retrying': 'Retrying…',
    'term.copy': 'Copy',
    'term.paste': 'Paste',
    'term.find': 'Find',
    'term.prev': 'Previous match',
    'term.next': 'Next match',
    'term.noMatch': 'No matches',
    'term.matchOf': '{i}/{n}',
    'term.pasteWarn': 'Paste {n} lines?',
    'common.confirm': 'Confirm',

    'boot.failed': 'RusticTerm failed to start: {error}',
  },
  pl: {
    'common.cancel': 'Anuluj',
    'common.save': 'Zapisz',
    'common.edit': 'Edytuj',
    'common.delete': 'Usuń',
    'common.name': 'Nazwa',
    'common.type': 'Typ',
    'common.host': 'Host',
    'common.port': 'Port',
    'common.user': 'Użytkownik',
    'common.password': 'Hasło',
    'common.remove': 'Usuń',
    'common.session': 'Sesja',

    'settings.title': 'Ustawienia',
    'settings.theme': 'Motyw interfejsu',
    'settings.scheme': 'Schemat kolorów',
    'settings.preview': 'Podgląd schematu',
    'settings.fontsize': 'Rozmiar czcionki',
    // 0.6.2: rozmiar tekstu panelu plików + listy sesji (Marek: za małe na
    // 2560x1440 / laptopie 125%). Czcionka terminala zostaje przy
    // 'settings.fontsize'.
    'settings.panelFontSize': 'Rozmiar liter paneli',
    'settings.panelFontSizeHint': 'Panel plików i lista sesji. Działa też Ctrl+kółko nad panelem.',
    'settings.fontfamily': 'Rodzina czcionki',
    'settings.fontfamily.system': 'Systemowy',
    'settings.fontfamily.dejavu': 'DejaVu Sans Mono',
    'settings.fontfamily.cascadia': 'Cascadia',
    'settings.fontfamily.generic': 'Monospace generyczny',
    'settings.scrollback': 'Bufor (linii)',
    'settings.apply': 'Zastosuj',
    'settings.restore': 'Przywracaj karty po starcie',
    'settings.followCwd': 'Podążaj za cd w terminalu',
    'settings.followCwdHint': 'Panel plików podąża za katalogiem powłoki.',
    'settings.language': 'Język',
    'settings.version': 'Wersja',
    'settings.tab.appearance': 'Wygląd',
    'settings.tab.general': 'Ogólne',

    'empty.guidance': 'Brak otwartych sesji — uruchom nową lub zaimportuj istniejące.',
    'empty.newsession': 'Nowa sesja',

    'lang.system': 'System',
    'lang.pl': 'Polski',
    'lang.en': 'English',

    'qc.title': 'Szybkie połączenie',
    'qc.hint': 'użytkownik@host[:port]  lub  host[:port]',
    'qc.connect': 'Połącz',
    'qc.connectTo': 'Połącz z {host}',
    'qc.username': 'nazwa użytkownika',

    'sidebar.recents': '★ OSTATNIE',
    'sidebar.duplicate': 'Duplikuj',
    'sidebar.copyName': '{name} (kopia)',
    'sidebar.search': 'Szukaj sesji…',
    'sidebar.noMatches': 'Brak wyników',

    'import.title': 'Importuj sesje',
    'import.apply': 'Importuj',
    'import.empty': 'Brak pozycji do importu',
    'import.duplicate': 'duplikat',
    'cfg.exportTitle': 'Eksport konfiguracji',
    'cfg.includeSecrets': 'Dołącz hasła',
    'cfg.export': 'Eksportuj',
    'cfg.importTitle': 'Importowanie konfiguracji',
    'cfg.applySettings': 'Zastosuj też ustawienia',

    'dialog.newTitle': 'Nowa sesja',
    'dialog.editTitle': 'Edytuj sesję: {name}',
    'dialog.createOpen': 'Utwórz i otwórz',
    'dialog.shell': 'Powłoka (opcjonalna)',
    'dialog.auth': 'Uwierzytelnianie',
    'dialog.keypath': 'Ścieżka klucza',
    'dialog.keypassphrase': 'Passfraza klucza',
    'dialog.jumphost': 'Host skoku (użytkownik@host[:port])',
    'dialog.forwards': 'Przekierowania portów',
    'dialog.addForward': '+ Dodaj przekierowanie',
    'dialog.agent': 'Użyj ssh-agent',
    'fw.local': 'L (lokalne)',
    'fw.remote': 'R (zdalne)',
    'fw.dynamic': 'D (SOCKS)',
    'fw.bindport': 'Port lokalny',
    'fw.desthost': 'Host docelowy',
    'fw.destport': 'Port docelowy',
    'dialog.device': 'Urządzenie',
    'dialog.baud': 'Baud',
    'dialog.databits': 'Bity danych',
    'dialog.parity': 'Parzystość',
    'dialog.stopbits': 'Bity stopu',
    'dialog.domain': 'Domena',
    'dialog.width': 'Szerokość',
    'dialog.height': 'Wysokość',

    'auth.password': 'Hasło',
    'auth.keyfile': 'Plik klucza',
    'auth.interactive': 'Interaktywne (keyboard-interactive)',

    'type.ssh': 'SSH',
    'type.local': 'LOKALNE',
    'type.telnet': 'TELNET',
    'type.serial': 'SERIOWY',
    'type.rdp': 'RDP',

    'label.terminal': 'Terminal',
    'label.local': 'Lokalna',
    'label.rdp': 'RDP {host}',

    'status.noPane': 'brak panelu',
    'status.localShell': 'lokalna powłoka',
    'status.theme': 'motyw: {name}',
    'status.connected': 'Połączono',
    'status.reconnecting': 'Ponowne łączenie…',
    'status.down': 'Brak połączenia',

    'tip.quickconnect': 'Szybkie połączenie (Ctrl+K)',
    'tip.newsession': 'Nowa sesja',
    'tip.import': 'Importuj sesje',
    'tip.exportcfg': 'Eksportuj konfigurację',
    'tip.cfgimport': 'Importuj konfigurację',
    'tip.settings': 'Ustawienia',
    // 0.6.2: uchwyty zmiany szerokości (role=separator; etykieta przez title).
    'tip.resizeSidebar': 'Zmień szerokość listy sesji',
    'tip.resizeFiles': 'Zmień szerokość panelu plików',
    'tip.upload': 'Prześlij plik',
    'tip.mkdir': 'Nowy folder',
    'tip.rename': 'Zmień nazwę…',
    'tip.newtab': 'Nowa karta (Ctrl+T)',
    'tip.files': 'Pliki',
    'tip.broadcast': 'Rozsyłaj wejście do paneli',

    'sftp.title': 'Pliki',
    'sftp.empty': 'pusty katalog',
    'sftp.connecting': 'Łączę SFTP {user}@{host}…',
    'sftp.error': 'SFTP: {błąd}',
    'sftp.loading': 'Ładowanie…',
    'sftp.count': 'Elementów: {n}',
    'sftp.downloading': 'Pobieranie {name}…',
    'sftp.saved': 'Zapisano w {dir}',
    'sftp.downloadError': 'Pobieranie: {błąd}',
    'sftp.uploading': 'Wysyłanie {name}…',
    'sftp.uploaded': 'Wysłano {name}',
    'sftp.uploadError': 'Wysyłanie: {błąd}',
    'sftp.downloadN': 'Pobierz ({n})',
    'sftp.cancel': 'Anuluj',
    // T3 (0.6.0): mkdir/rename flows + replace confirmation (N3).
    'sftp.mkdir': 'Nowy folder',
    'sftp.newFolderPrompt': 'Nazwa folderu:',
    'sftp.rename': 'Zmień nazwę…',
    'sftp.renamePrompt': 'Nowa nazwa:',
    'sftp.replaceConfirm': '"{name}" już istnieje. Zastąpić?',
    'sftp.replaceBtn': 'Zastąp',
    'sftp.badName': 'Nieprawidłowa nazwa: {reason}',
    'sftp.badReason.empty': 'pusta',
    'sftp.badReason.dot': '"." i ".." są niedozwolone',
    'sftp.badReason.slash': 'nie może zawierać "/"',
    // T4 (0.6.0): menu kontekstowy wiersza + potwierdzenie usunięcia + modal
    // właściwości. deleteMany unika odmiany liczebników (brak reguł many w
    // i18n) — „Usunąć zaznaczone (N)?" jest poprawne dla każdej liczby.
    'sftp.properties': 'Właściwości…',
    'sftp.download': 'Pobierz',
    'sftp.deleteConfirmTitle': 'Usunąć "{name}"?',
    'sftp.deleteDirSuffix': 'oraz całą jego zawartość',
    'sftp.deleteMany': 'Usunąć zaznaczone ({n})?',
    'sftp.keepBtn': 'Zachowaj',
    'sftp.size': 'Rozmiar',
    'sftp.modified': 'Zmodyfikowano',
    'sftp.permissions': 'Uprawnienia',
    'sftp.owner': 'Właściciel',
    'sftp.group': 'Grupa',
    'sftp.other': 'Inni',
    'sftp.chmodDone': 'Uprawnienia ustawione na {mode}',
    // T5 (0.6.0): drag & drop OS→panel. Liczby w nawiasach po rzeczowniku —
    // bez reguł odmiany (ten sam wzorzec co sftp.downloadN / sftp.deleteMany).
    'sftp.dropHere': 'Upuść pliki, aby je przesłać',
    'sftp.uploadFolder': 'Przesłać pliki ({files}) w katalogach ({folders})?',
    // T7 (0.6.0): edytor zdalnych plików. {size} to surowa liczba bajtów
    // sparsowana z błędu serwera „file too large".
    'sftp.notUtf8': 'Ten plik nie jest w UTF-8 — edycja uszkodziłaby znaki.',
    'sftp.binary': 'Ten plik wygląda na binarny — edytor otwiera tylko pliki tekstowe.',
    'sftp.tooLarge': 'Plik za duży do edycji ({size} bajtów).',
    'sftp.overwrite': 'Nadpisać zdalny plik?',
    'sftp.overwriteBody': 'Plik zmienił się na serwerze od czasu otwarcia. Zapis zastąpi go Twoją wersją.',
    'sftp.overwriteBtn': 'Nadpisz',
    'sftp.discard': 'Odrzucić niezapisane zmiany?',
    'sftp.discardBody': 'Twoje zmiany zostaną utracone.',
    'sftp.discardBtn': 'Odrzuć',

    'term.hostkeyChanged': 'Zmieniony klucz hosta',
    'term.hostkeyUnknown': 'Nieznany klucz hosta',
    'term.hostkeyChangedBody':
      'Klucz hosta {host} ZMIENIŁ SIĘ!\nZapisany:  {stored}\nPrzekazany: {presented}\n\nZaakceptować nowy klucz?',
    'term.hostkeyUnknownBody':
      'Nieznany klucz hosta {host} — odcisk {fingerprint}. Zaakceptować?',
    'term.reject': 'Odrzuć',
    'term.accept': 'Zaakceptuj',
    'term.authRequired': 'Wymagane uwierzytelnienie',
    'term.answer': 'Odpowiedź:',
    'term.submit': 'Wyślij',
    'term.exited': 'zakończono',
    'term.reconnect': 'Połącz ponownie',
    'term.previousSession': 'poprzednia sesja',
    'term.retrying': 'Ponawianie…',
    'term.copy': 'Kopiuj',
    'term.paste': 'Wklej',
    'term.find': 'Znajdź',
    'term.prev': 'Poprzedni wynik',
    'term.next': 'Następny wynik',
    'term.noMatch': 'Brak wyników',
    'term.matchOf': '{i}/{n}',
    'term.pasteWarn': 'Wkleić {n} linii?',
    'common.confirm': 'Potwierdź',

    'boot.failed': 'RusticTerm nie wystartował: {error}',
  },
};

let lang = 'en';

/// Test-only access to a language dictionary (T2, 0.3.0 — key-parity test
/// asserts PL/EN sets are identical). Unknown language ⇒ empty object.
export function dictFor(l) {
  return DICT[l] || {};
}

/// Resolve the UI language from settings + navigator. Explicit "pl"/"en"
/// wins; anything else (including null) follows the browser locale.
export function resolveLanguage(settings) {
  const pref = settings && settings.language;
  if (pref === 'pl' || pref === 'en') return pref;
  const nav = String((typeof navigator !== 'undefined' && navigator.language) || 'en')
    .slice(0, 2)
    .toLowerCase();
  return nav === 'pl' ? 'pl' : 'en';
}

export function setLanguage(l) {
  lang = l === 'pl' || l === 'en' ? l : 'en';
}

export function currentLang() {
  return lang;
}

/// Translate `key`; `vars` fill {name} placeholders. Falls back EN, then the
/// key itself — never undefined.
export function t(key, vars) {
  const s =
    (DICT[lang] && DICT[lang][key]) ?? DICT.en[key] ?? key;
  if (!vars) return s;
  return s.replace(/\{(\w+)\}/g, (m, k) =>
    vars[k] !== undefined ? String(vars[k]) : m
  );
}

/// Re-apply translations to every annotated element under `root` and sync
/// <html lang>. Cheap enough to call on every settings:changed.
export function applyI18n(root = document) {
  for (const el of root.querySelectorAll('[data-i18n]')) {
    el.textContent = t(el.dataset.i18n);
  }
  for (const el of root.querySelectorAll('[data-i18n-title]')) {
    el.title = t(el.dataset.i18nTitle);
  }
  for (const el of root.querySelectorAll('[data-i18n-placeholder]')) {
    el.placeholder = t(el.dataset.i18nPlaceholder);
  }
  // 0.6.2: resize handles carry an accessible name that must follow the
  // language (role=separator has no visible text).
  for (const el of root.querySelectorAll('[data-i18n-aria-label]')) {
    el.setAttribute('aria-label', t(el.dataset.i18nAriaLabel));
  }
  if (root === document) document.documentElement.lang = lang;
}