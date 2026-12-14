import './lib/styles/global.css';
import { mount } from 'svelte';
import App from './App.svelte';

const target = document.getElementById('app');
if (!target) throw new Error('корневой узел #app не найден');

const app = mount(App, { target });
document.getElementById('boot')?.remove();
export default app;
