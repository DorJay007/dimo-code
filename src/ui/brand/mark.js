// Keep the left stroke in the terminal foreground for light and dark themes.
export function dimoMark() {
  const color = process.stdout.isTTY && !process.env.NO_COLOR && process.env.TERM !== 'dumb';
  const rgb = /truecolor|24bit/i.test(process.env.COLORTERM || '');
  function tint(text, value, fallback) {
    if (!color) return text;
    return '\x1b[' + (rgb ? '38;2;' + value : fallback) + 'm' + text + '\x1b[39m';
  }
  return [
    '╭━━' + tint('━', '122;179;239', 94) + tint('╸', '142;132;230', 95) + '  ',
    '┃ ❯ ● ' + tint('┃', '165;134;223', 95),
    '╰━━' + tint('━', '224;154;168', 91) + tint('━', '235;148;134', 91) + tint('╯', '116;207;162', 92) + ' '
  ];
}
