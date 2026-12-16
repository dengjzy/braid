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
  const url = 'https://github.com/dengjzy/braid/blob/main/docs/START.md';
  const prompt = zh ? '请阅读 '+url+'，检查系统和构建依赖，在独立目录编译 Braid，说明如何验证双机直连。安装依赖或更改网络前请先征得我的同意。' : 'Read '+url+'. Check OS and dependencies, build Braid in an isolated folder, and explain how to verify Direct on two computers. Ask before installing dependencies or changing network settings.';
  try {
    await navigator.clipboard.writeText(prompt);
    select('#result').textContent = zh ? '已复制，粘贴到你的编程助手中。' : 'Copied. Paste into your coding assistant.';
  } catch { select('#result').textContent = prompt; }
};
