#!/bin/sh
# jarvis-bio сам выбирает библиотеку и модель голоса и говорит, почему не смог.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
mkdir -p "$t/own" "$t/stock" "$t/custom"
gcc -O2 -Wall -Wextra -Werror -shared -fPIC -o "$t/libtflite.so" "$here/tests/bio_models.c"
gcc -O2 -Wall -Wextra -Werror -DDEFAULT_BIO_DIR="\"$t/stock\"" -DCUSTOM_BIO_DIR="\"$t/custom\"" -o "$t/own/jarvis-bio" "$here/jarvis_bio.c" -ldl -lm

# model <папка> <body> <head> <метка> [сдвиг кадра] [длина кадра]
model() {
    mkdir -p "$1/tflite-online-ecapa-tdnn-frontend"
    echo "$2" > "$1/tflite-online-ecapa-tdnn-frontend/body.tflite"
    echo "$3" > "$1/tflite-online-ecapa-tdnn-frontend/head.tflite"
    printf '{ "compatibility-tag": "%s", "embedding-dim": 1 }' "$4" > "$1/tflite-online-ecapa-tdnn-frontend/config.json"
    printf '{ "frame-length": %s, "frame-shift": %s }' "${6:-40.0}" "${5:-24.0}" > "$1/features_config.json"
}
clean() { rm -rf "$t/stock" "$t/custom" "$t/own/bio_lingware"; mkdir -p "$t/stock" "$t/custom"; }
code=0
bio() { code=0; head -c 32000 /dev/zero | "$t/own/jarvis-bio" "$@" > "$t/answer" 2> "$t/errors" || code=$?; }
fail() { echo "ОШИБКА: $1"; echo "код $code"; cat "$t/answer" "$t/errors"; exit 1; }
has() { grep -q -- "$1" "$t/$2" || fail "нет «$1» в $2"; }

model "$t/stock" body "head 512" stock-v1
bio --bio; [ $code = 2 ] || fail "без библиотеки код 2"; has "нет libtflite.so" errors; has "$t/own" errors
echo мусор > "$t/own/libtflite.so"; bio --bio; [ $code = 2 ] || fail "битая библиотека"; has "не открылась" errors
cp "$t/libtflite.so" "$t/own/libtflite.so"
bio --bio; [ $code = 0 ] || fail "библиотека владельца"; has '"model":"stock-v1","stock":true' answer; [ ! -s "$t/errors" ] || fail "лишние сообщения"

# Модель прошивки библиотеке не подходит: берём ту, что скачала Алиса. Текст библиотеки ответ не портит.
model "$t/stock" old old stock-old 10.0
model "$t/custom/46445e47" body "head 192" next_v3
bio --bio; [ $code = 0 ] || fail "модель Алисы"; has '"model":"next_v3","stock":false' answer; has "SPLIT_V" errors
[ "$(wc -l < "$t/answer")" = 1 ] || fail "ответ из одной строки"
bio --selftest; [ $code = 0 ] || fail "самопроверка без контрактивации"; has '"ca":{"rc":-1}' answer; has '"ok":true' answer; has '"emb_dim":192' answer

# Алиса обновила модель, прежняя папка осталась: нужна новая.
clean; model "$t/custom/b" body "head 192" new; model "$t/custom/a" body "head 192" old; touch -d @1000 "$t/custom/a"
bio --bio; has '"model":"new"' answer
touch -d @1000 "$t/custom/b"; touch "$t/custom/a"; bio --bio; has '"model":"old"' answer

# Рабочую модель прошивки не меняем, папка владельца главнее.
model "$t/stock" body "head 512" stock-v1 10.0
bio --bio; has '"model":"stock-v1"' answer
model "$t/own/bio_lingware" body "head 256" mine
bio --bio; has '"model":"mine","stock":false' answer

# Другие кадры и другой звук вернули бы бессмыслицу.
clean; model "$t/custom/a" body "head 192" a 10.0
bio --bio; [ $code = 3 ] || fail "чужие кадры"; has '"rc":-2' answer; has "рассчитана на другие кадры" errors
clean; model "$t/custom/a" body "head 192" a 24.0 25.0
bio --bio; [ $code = 3 ] || fail "чужая длина кадра"; has "рассчитана на другие кадры" errors
clean; model "$t/custom/a" body64 "head 192" a
bio --bio; [ $code = 3 ] || fail "чужой звук"; has "ждёт другой звук" errors
clean; bio --bio; [ $code = 3 ] || fail "моделей нет"; has "на колонке её нет" errors

# Не хватило памяти — это на минуту, другую модель из-за этого не берём.
model "$t/stock" big "head 512" stock-v1; model "$t/custom/a" body "head 192" a
bio --bio; [ $code = 3 ] || fail "память"; has '"rc":-7' answer

# Метка попадает в JSON: ничего, кроме простых символов.
clean; model "$t/stock" body "head 512" 'a\"b'
bio --bio; [ $code = 0 ] || fail "странная метка"; has '"model":"a"' answer
echo "jarvis-bio: проверки прошли"
