const select = s => document.querySelector(s);
const labels = [...document.querySelectorAll('[data-zh]')];
for (const label of labels) label.dataset.en = label.textContent;
let zh;
function language(chinese) {
  zh = chinese;
  document.documentElement.lang = zh ? 'zh-CN' : 'en';
  for (const label of labels) label.textContent = label.dataset[zh ? 'zh' : 'en'];
  select('#lang').textContent = zh ? 'EN' : '中文';
  select('#result').textContent = '';
}
language(navigator.language.startsWith('zh'));
select('#lang').onclick = () => language(!zh);
const buttons = [...document.querySelectorAll('.tabs button')];
buttons.forEach((button, i) => button.onclick = () => {
  for (const b of buttons) b.setAttribute('aria-pressed', String(b === button));
  select('#flow').setAttribute('href', ['#a','#b','#c'][i]);
  select('#route').textContent = ['Direct · 4 ms','Tailscale · 38 ms','NetBird · 55 ms'][i];
});
select('#prompt').onclick = async () => {
  const url = 'https://dengjzy.github.io/braid/SKILL.md';
  const prompt = zh ? '阅读 '+url+'，在本机安装、配置并验证 Braid（提权和核对 6 位配对码前请先向我确认）。' : 'Read '+url+' and install, configure, and verify Braid on this machine. Ask me before privilege elevation or approving pairing codes.';
  try {
    await navigator.clipboard.writeText(prompt);
    select('#result').textContent = zh ? '已复制，粘贴到你的 AI 编程助手中。' : 'Copied. Paste into your AI coding assistant.';
  } catch { select('#result').textContent = prompt; }
};
