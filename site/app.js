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
  const url = 'https://github.com/dengjzy/braid/blob/v0.1.0/docs/START.md';
  const prompt = zh ? '请参考 '+url+'，用已有的 Braid 程序引导我配对两台设备并验证连通性。由我核对数字和批准加入。' : 'Use '+url+' to guide me through pairing and verifying two devices with my existing Braid build. Leave verification and approval to me.';
  try {
    await navigator.clipboard.writeText(prompt);
    select('#result').textContent = zh ? '已复制，粘贴到你的编程助手中。' : 'Copied. Paste into your coding assistant.';
  } catch { select('#result').textContent = prompt; }
};
