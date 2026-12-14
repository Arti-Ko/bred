// Самопроверка разбора своих эмодзи и стикеров.
//
// Стикеры «не работали» потому, что ядро принимало имя на любом алфавите, а
// лента узнавала только латиницу. Проверка держит оба конца одним правилом.
//
// Запуск: pnpm test:format

import { voiceNote, roundVideo, loneSticker, messageSticker, stickerFile, tokenize, validEmojiName } from '../src/lib/format';
import { parse } from '../src/lib/markdown';

let failed = 0;
function ok(name: string, condition: boolean, extra = ''): void {
  if (!condition) failed++;
  console.log(`${condition ? '  ok  ' : 'ПРОВАЛ '} ${name}${extra ? ` — ${extra}` : ''}`);
}

const sent = { body: ':котик:', deleted: false, attachments: [stickerFile('котик', 'old')] };
const changed = { котик: { sticker: true, hash: 'new' } };
ok('стикер до синхронизации набора', messageSticker(sent, {})?.hash === 'old');
ok('замена картинки не меняет историю', messageSticker(sent, changed)?.hash === 'old');
ok('старое сообщение без хеша', messageSticker({ ...sent, attachments: [] }, changed)?.hash === 'new');
ok('удалённый стикер скрыт', !messageSticker({ ...sent, deleted: true }, changed));
ok('обычное вложение не скрыто', !messageSticker({ ...sent, attachments: [{ ...sent.attachments[0], name: 'cat.png' }] }, {})?.attached);

const video = { ...sent, body: '', attachments: [{ name: 'bred-round-123.mp4', hash: 'clip', mime: 'video/mp4' }] };
ok('кружок распознан', roundVideo(video) === 'clip');
ok('удалённый кружок скрыт', !roundVideo({ ...video, deleted: true }));
ok('видео с подписью не прячет текст', !roundVideo({ ...video, body: 'текст' }));
ok('обычное видео остаётся файлом', !roundVideo({ ...video, attachments: [{ ...video.attachments[0], name: 'test.mp4' }] }));

const known = {
  котик: { sticker: true },
  parrot: { sticker: false },
  'ёж_2': { sticker: true },
};

console.log('свои эмодзи и стикеры');
ok('стикер с русским именем узнаётся', loneSticker(':котик:', known) === 'котик');
ok('и с пробелами вокруг', loneSticker('  :котик: ', known) === 'котик');
ok('с ё, цифрой и подчёркиванием', loneSticker(':ёж_2:', known) === 'ёж_2');
ok('эмодзи — не стикер', loneSticker(':parrot:', known) === null);
ok('неизвестное имя — просто текст', loneSticker(':пёс:', known) === null);

const tokens = tokenize('смотри :котик: и :parrot: в 12:30:15', known);
ok(
  'в тексте узнаются оба',
  tokens.filter((t) => t.emoji).map((t) => t.emoji).join(',') === 'котик,parrot',
);
ok('время с двоеточиями не ломается', tokens.map((t) => t.text).join('') === 'смотри :котик: и :parrot: в 12:30:15');

ok('имя на кириллице годится', validEmojiName('котик'));
ok('пробел в имени — нет', !validEmojiName('два слова'));
ok('тридцать три знака — нет', !validEmojiName('я'.repeat(33)));
ok('пустое — нет', !validEmojiName(''));

console.log('описание выпуска');
{
  const blocks = parse(
    '# Заголовок\n\n🎧 **Звук** лучше, `код` и [ссылка](https://x.y)\n- пункт\n2. второй\n> цитата\n---\n<b>не тег</b>',
  );
  ok('заголовок', blocks[0].kind === 'h1' && blocks[0].inline[0].text === 'Заголовок');
  const intro = blocks[1].inline;
  ok('жирный', intro.some((piece) => piece.bold && piece.text === 'Звук'));
  ok('код', intro.some((piece) => piece.code && piece.text === 'код'));
  ok('ссылка не уводит окно — только текст и адрес', intro.some((piece) => piece.href === 'https://x.y' && piece.text === 'ссылка'));
  ok('список', blocks[2].kind === 'li' && blocks[3].number === 2);
  ok('цитата и черта', blocks[4].kind === 'quote' && blocks[5].kind === 'rule');
  ok('разметка из сети остаётся текстом', blocks[6].inline[0].text === '<b>не тег</b>');
}

for (const [ext,mime] of [['weba','audio/webm'],['m4a','audio/mp4']]) {
  const file = {name:'bred-voice-123.'+ext,mime,hash:'voice'};
  const msg = {...video,attachments:[file]};
  ok('голосовое '+ext,voiceNote(msg)==='voice' && !roundVideo(msg));
  ok('удалено',!voiceNote({...msg,deleted:true}));
  ok('с подписью',!voiceNote({...msg,body:'текст'}));
  ok('подмена формата',!voiceNote({...msg,attachments:[{...file,mime:'video/mp4'}]}));
}

if (failed > 0) throw new Error(`провалов: ${failed}`);
console.log('\nвсё сошлось');
