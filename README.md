# NEON//CORE v4 Audio Wide

Динамическая панель Touch Bar для Intel MacBook с T2 под Fedora 44 и рабочим
`tiny-dfr` 0.3.7. NEON устанавливается поверх штатного tiny-dfr. Для установки
достаточно этого репозитория, предыдущие версии NEON не требуются.

- Короткое нажатие Fn переключает основную панель, F1–F12, графики CPU/RAM и музыку.
- На основной панели есть часы, заряд, кнопки яркости и клавиатурной подсветки.
- Музыкальная панель отображает данные MPRIS, перемотку и спектр звука. Касание
  спектра переключает BARS, WAVE и KITT. Захват PCM используется для спектра
  во время воспроизведения.
- Меню AUDIO переключает устройства ввода и вывода и управляет мутом микрофона.
- После простоя панель приглушается. Первое касание будит её.

## Сборка и тесты

~~~bash
sudo dnf install cargo rust gcc pkgconf-pkg-config cairo-devel freetype-devel \
  fontconfig-devel libinput-devel librsvg2-devel systemd-devel
bash build.sh
~~~

Запускайте `build.sh` без sudo. Скрипт проверяет зависимости, запускает тесты
Python и Rust, собирает `source/target/release/tiny-dfr` и проверяет обе версии
конфигурации встроенным валидатором. После успешной проверки он записывает
SHA-256 бинарника в `build-receipt.sha256`. Для сборки без сети с уже
скачанными зависимостями используйте `CARGO_NET_OFFLINE=true bash build.sh`.

Готовый архив для Fedora 44 x86_64 включает бинарник и файл с его контрольной
суммой. Шаг сборки в этом архиве можно пропустить. Если нужны только тесты
Python, выполните `python3 -B -m unittest discover -s tests -v`.

## Установка на Fedora

Проверьте, что штатный Touch Bar работает и `systemctl is-active tiny-dfr.service`
возвращает `active`. Если уже установлена предыдущая версия NEON, сначала
верните штатный tiny-dfr её установщиком. Автономный установщик сохраняет
существующий штатный конфиг и отказывается перезаписывать файлы старой NEON.

~~~bash
sudo dnf install python3-dbus pulseaudio-utils wireplumber
sudo /usr/bin/python3 -EB install.py install
~~~

Запускайте команду из своей графической сессии. Для подсистемы аудио установщик
использует аккаунт, вызвавший sudo. Его можно указать явно через
`install.py install --user ИМЯ`. Установщик сохраняет исходный конфиг в
`/var/lib/neon-core-v4/original.toml`, если он существовал, затем подключает
отдельный рендерер и запускает обновление графиков. При ошибке запуска он
пытается восстановить штатную конфигурацию. Пакет tiny-dfr предоставляет
службу, правила udev и штатные ресурсы.

Проверьте на самом Mac переключение Fn, касания, обновление графиков,
приглушение, перемотку и выбор аудиоустройств. Для диагностики выполните:

~~~bash
systemctl status tiny-dfr.service neon-core-v4.service --no-pager
journalctl -b -u tiny-dfr.service -u neon-core-v4.service -n 80 --no-pager
~~~

## Откат

~~~bash
sudo /usr/bin/python3 -EB /usr/local/lib/neon-core-v4/install.py rollback
~~~

Откат восстанавливает сохранённый конфиг и штатный запуск tiny-dfr. Если
конфиг меняли вручную после установки, обычный откат сохраняет резервную копию
и останавливается, чтобы не затереть изменения.

## Лицензии

[MIT](LICENSE) для NEON. Источники [tiny-dfr v0.3.7](https://github.com/AsahiLinux/tiny-dfr/tree/v0.3.7)
и их ресурсы сохраняют исходные уведомления в [source/LICENSE](source/LICENSE)
и [source/LICENSE.material](source/LICENSE.material).
