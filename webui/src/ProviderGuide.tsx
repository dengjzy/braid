import { LABELS, type Driver, type DriverName } from './api';

// Keep third-party destinations independent of the node, the form and its secrets.
const providers = {
  netbird: {
    consoleHost: 'app.netbird.io', docsHost: 'docs.netbird.io',
    action: '获取 Setup Key',
    steps: '在 Settings → Setup Keys 选择 Create Setup Key。每台设备单独创建一次性密钥，勿填 API Token。保存密钥并重启后，到 Peers 查看设备和审批状态。',
  },
  tailscale: {
    consoleHost: 'console.tailscale.com', docsHost: 'tailscale.com',
    action: '获取 Auth Key',
    steps: '在 Keys 选择 Generate auth key。每台设备单独生成一次性密钥，勿填 API Access Token。保存密钥并重启后，到 Machines 查看设备和审批状态。',
  },
  zerotier: {
    consoleHost: 'central.zerotier.com', docsHost: 'docs.zerotier.com',
    action: '查找 Network ID',
    steps: '在 Central 打开目标网络，复制顶部的 16 位十六进制 Network ID。同一网络的设备填写相同 ID。保存并重启后，私有网络需在 Member Devices 核对并授权新设备。',
  },
};

function official(value: string, host: string) {
  try {
    const url = new URL(value);
    return url.protocol === 'https:' && url.host === host && !url.username && !url.password;
  } catch {
    return false;
  }
}

export function ProviderGuide({ driver, links }: { driver: DriverName; links?: Driver['provider_links'] }) {
  if (driver !== 'netbird' && driver !== 'tailscale' && driver !== 'zerotier') return null;
  const { consoleHost, docsHost, action, steps } = providers[driver];
  const name = LABELS[driver];
  return (
    <aside className="provider-guide" aria-label={name + ' 接入指引'}>
      {links && official(links.console, consoleHost) && official(links.docs, docsHost) && <div>
        <a href={links.console} target="_blank" rel="noopener noreferrer" referrerPolicy="no-referrer">
          前往 {name} {action}
          <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden>
            <path d="M6 3H3v10h10v-3M8 2h6v6M14 2 7 9" />
          </svg>
        </a>
        <a href={links.docs} target="_blank" rel="noopener noreferrer" referrerPolicy="no-referrer"
          aria-label={name + ' 官方说明'}>官方说明</a>
      </div>}
      <p>{steps}</p>
    </aside>
  );
}
