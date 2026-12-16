import '@ui-sdk/core/web.css';
import './styles.css';
import './views.css';
import './settings.css';
import './agent';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';

const container = document.getElementById('root');
if (container) {
  const root = createRoot(container);
  root.render(<StrictMode><App /></StrictMode>);
  import.meta.hot?.dispose(() => root.unmount());
}
import './desktop.css';
import './controls.css';
import './network.css';
