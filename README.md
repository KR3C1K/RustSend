# RustSend

**RustSend** to eksperymentalna wersja LocalSend z interfejsem graficznym napisanym w całości w Rust. Jest to **fork [localsend/localsend](https://github.com/localsend/localsend)** — implementacja protokołu, kryptografia, multicast, serwer HTTP i zasoby graficzne pochodzą z projektu LocalSend. Dziękujemy jego autorom i współtwórcom. RustSend nie jest powiązany z oficjalnym projektem LocalSend.

Główne źródła naszej wersji znajdują się w [`support/prototypes/rust_gui/`](support/prototypes/rust_gui/). Pozostałe katalogi (`app/`, `packages/`, `cli/`, `server/`) to kod upstreamu, z którego korzystamy.

## Co dodaje RustSend

- Interfejs oparty o `eframe`/`egui`, z układem wzorowanym na LocalSend: lewy pasek **Receive / Send / Settings**, karty wyboru plików i listę urządzeń w formie przycisków.
- Serwer HTTPS protokołu v2 i multicast discovery uruchamiane automatycznie, wyłączane przy zakończeniu aplikacji.
- **Stały fingerprint** — certyfikat i klucz zapisywane w `~/.config/rustsend/identity.pem`.
- **Ustawienia** zapisywane w `~/.config/rustsend/settings.json`: nazwa urządzenia, folder odbioru z wyborem przez selektor, Quick Save, PIN, język (English / Polski / System), motyw i zachowanie trayu.
- **Quick Save**: po włączeniu pliki zapisują się automatycznie, po wyłączeniu każda przesyłka wymaga potwierdzenia Akceptuj / Odrzuć.
- Wysyłanie tekstu oraz plików i folderów (prepare-upload + upload), odbiór z zapisem do wybranego katalogu, ulubione urządzenia.
- Ikona okna i trayu wzorowana na oryginalnym logo LocalSend (kwadrat z przerywanym konturem), z wyborem koloru w ustawieniach.
- PIN wymagany przy odbiorze (z restartem serwera po zmianie), historia odebranych plików oraz odbiór przez WWW (`WebMode::Upload`).
- Natywny tray KDE/StatusNotifier przez `ksni` z opcją minimalizacji do trayu.

## Budowa i uruchomienie

```bash
cd support/prototypes/rust_gui
CARGO_TARGET_DIR=/tmp/rustsend-target cargo build
CARGO_TARGET_DIR=/tmp/rustsend-target cargo run
```

Projekt jest samodzielnym pakietem Rust spoza workspace'u — nie zmienia plików konfiguracyjnych upstreamu. Na KDE Plasma działa natywnie na Wayland; okna dialogów plików obsługuje przez XDG desktop portal.

Szczegóły w [`support/prototypes/rust_gui/README.md`](support/prototypes/rust_gui/README.md).

## Czego jeszcze nie ma

To prototyp, nie pełny odpowiednik aplikacji Flutter. **Przetestowane i działające**: odbiór z PIN-em, historia zapisanych plików, odbiór przez WWW (`WebMode::Upload`), konfigurowalny język i kolor ikony, paski postępu wysyłania i odbierania oraz wysyłanie jednym kliknięciem w kartę urządzenia. Nadal brakuje m.in. web send (wysyłania przez przeglądarkę), pełnego katalogu tłumaczeń i integracji mobilnych (Android SAF, iOS). Jądro protokołu w `packages/core` obsługuje znaczną część tych funkcji — brakuje warstwy interfejsu.

## Współtwórcy

Lista autorów forkku i podziękowania dla współtwórców projektu źródłowego: [`CONTRIBUTORS.md`](CONTRIBUTORS.md).

## Licencja

Kod i zasoby pochodzące z LocalSend pozostają pod licencją upstreamu — zobacz [`LICENSE`](LICENSE). Kod RustSend dostarczany jest „jak jest", jako prototyp.
