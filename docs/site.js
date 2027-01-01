// Colour schemes as shipped in the app (frontend/js/terminal.js):
// background, foreground, then the 16 ANSI colours.
const SCHEMES = {
  'dark': '111111 eeeeee 6e6e6e e05252 45d168 b7b744 8e6cd8 c760c7 3cb9cc e9e9e9 9a9a9a bebebe e2e2e2 e98686 f1b1b1 f9dcdc 7ddf95 abeabb',
  'light': 'ffffff 1a1a1a 24292e cf222e 22863a b08800 0969da 5a32a3 0598bc 6a737d 66696d 9c9fa1 d3d4d5 dd646d e99ca1 f5d3d5 64aa75 9cc9a6',
  'solarized-dark': '002b36 839496 073642 dc322f 859900 b58900 268bd2 d33682 2aa198 eee8d5 51727b 8fa5aa cdd7d9 e7706d efa3a1 f8d6d5 aab84d c8d18c',
  'solarized-light': 'fdf6e3 657b83 eee8d5 dc322f 859900 b58900 268bd2 6c71c4 2aa198 073642 f3efe2 f7f5ec fcfaf7 e7706d efa3a1 f8d6d5 aab84d c8d18c',
  'monokai': '272822 f8f8f2 49483e f92672 a6e22e f4bf75 66d9ef ae81ff a1efe4 f8f8f2 807f78 adada8 dbdad8 fb679c fc9dc0 fed4e3 c1eb6d d7f2a1',
  'tango': '1e1e24 d3d7cf 000000 cc0000 4e9a06 c4a000 3465a4 75507b 06989a d3d7cf 4d4d4d 8c8c8c cccccc db4d4d e88c8c f5cccc 83b851 afd28f',
  'dracula': '1e1f29 f8f8f2 000000 ff5555 50fa7b f1fa8c bd93f9 ff79c6 8be9fd bbbbbb 555555 ff5555 50fa7b f1fa8c bd93f9 ff79c6 8be9fd ffffff',
  'nord': '2e3440 d8dee9 3b4252 bf616a a3be8c ebcb8b 81a1c1 b48ead 88c0d0 e5e9f0 373e4d 94545d 809575 b29e75 68809a 8c738c 6d96a5 aeb3bb',
  'iceberg': '161821 c6c8d1 1e2132 e27878 b4be82 e2a478 84a0c6 a093c7 89b8c2 c6c8d1 6b7089 e98989 c0ca8e e9b189 91acd1 ada0d3 95c4ce d2d4de',
  'rose-pine': '191724 e0def4 26233a eb6f92 31748f f6c177 9ccfd8 c4a7e7 ebbcba e0def4 6e6a86 eb6f92 31748f f6c177 9ccfd8 c4a7e7 ebbcba e0def4',
  'tokyo-night': '1a1b26 c0caf5 15161e f7768e 9ece6a e0af68 7aa2f7 bb9af7 7dcfff a9b1d6 414868 f7768e 9ece6a e0af68 7aa2f7 bb9af7 7dcfff c0caf5',
  'tokyo-night-day': 'e1e2e7 3760bf e9e9ed f52a65 587539 8c6c3e 2e7de9 9854f1 007197 6172b0 a1a6c5 f52a65 587539 8c6c3e 2e7de9 9854f1 007197 3760bf',
  'gruvbox-dark': '1e1e1e e6d4a3 161819 f73028 aab01e f7b125 719586 c77089 7db669 faefbb 7f7061 be0f17 868715 cc881a 377375 a04b73 578e57 e6d4a3',
  'one-half-dark': '282c34 dcdfe4 282c34 e06c75 98c379 e5c07b 61afef c678dd 56b6c2 dcdfe4 282c34 e06c75 98c379 e5c07b 61afef c678dd 56b6c2 dcdfe4',
  'argonaut': '0e1019 fffaf4 232323 ff000f 8ce10b ffb900 008df8 6d43a6 00d8eb ffffff 444444 ff2740 abe15b ffd242 0092ff 9a5feb 67fff0 ffffff',
  'cobalt2': '132738 ffffff 000000 ff0000 38de21 ffe50a 1460d2 ff005d 00bbbb bbbbbb 555555 f40e17 3bd01d edc809 5555ff ff55ff 6ae3fa ffffff',
  '3024-night': '090300 a5a2a2 090300 db2d20 01a252 fded02 01a0e4 a16a94 b5e4f4 a5a2a2 534f4d 908e8c cecdcc e66c63 efa19b f8d5d2 4dbe86 8dd5b1',
};

const root = document.documentElement;
const picker = document.getElementById('schemes');
const rgb = (h) => [0, 2, 4].map((i) => parseInt(h.slice(i, i + 2), 16));

function luminance(c) {
  const [r, g, b] = c.map((v) => {
    const x = v / 255;
    return x <= 0.03928 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

/** Move a colour towards black or white until it is readable on `bg`. */
function readable(color, bg, target) {
  const pole = luminance(bg) > 0.3 ? 0 : 255;
  let c = color;
  for (let i = 0; i < 20 && contrast(c, bg) < target; i++) c = c.map((v) => v + (pole - v) * 0.12);
  return c;
}

const css = (c) => `rgb(${c.map(Math.round).join(' ')})`;

function apply(name) {
  const c = SCHEMES[name].split(' ').map(rgb);
  const [bg, fg] = c;
  const light = luminance(bg) > 0.3;
  const link = readable(c[6], bg, 4.6);
  root.style.setProperty('--bg', css(bg));
  root.style.setProperty('--fg', css(readable(fg, bg, 7)));
  root.style.setProperty('--term-fg', css(fg));
  root.style.setProperty('--link', css(link));
  root.style.setProperty('--on-link', light ? '#fff' : css(bg));
  root.style.colorScheme = light ? 'light' : 'dark';
  for (let i = 0; i < 16; i++) root.style.setProperty(`--c${i}`, css(c[i + 2]));
  for (const b of picker.children) b.setAttribute('aria-pressed', String(b.dataset.name === name));
}

for (const [name, value] of Object.entries(SCHEMES)) {
  const c = value.split(' ');
  const b = document.createElement('button');
  b.type = 'button';
  b.dataset.name = name;
  b.style.background = `#${c[0]}`;
  b.style.color = `#${c[1]}`;
  const dots = document.createElement('span');
  dots.setAttribute('aria-hidden', 'true');
  for (const i of [3, 4, 5, 6, 7, 8]) {
    const d = document.createElement('i');
    d.style.background = `#${c[i]}`;
    dots.append(d);
  }
  b.append(name, dots);
  b.addEventListener('click', () => apply(name));
  picker.append(b);
}
apply('tokyo-night-day');
