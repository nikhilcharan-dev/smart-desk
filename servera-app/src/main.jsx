import { createRoot } from 'react-dom/client'
// Bundled, so the app never calls out to Google Fonts.
import '@fontsource/oxanium/300.css'
import '@fontsource/oxanium/400.css'
import '@fontsource/oxanium/500.css'
import '@fontsource/oxanium/600.css'
import '@fontsource/oxanium/700.css'
import '@fontsource/oxanium/800.css'
import '@fontsource/space-grotesk/300.css'
import '@fontsource/space-grotesk/400.css'
import '@fontsource/space-grotesk/500.css'
import '@fontsource/space-grotesk/600.css'
import '@fontsource/space-grotesk/700.css'
import '@fontsource/jetbrains-mono/300.css'
import '@fontsource/jetbrains-mono/400.css'
import '@fontsource/jetbrains-mono/500.css'
import '@fontsource/jetbrains-mono/600.css'
import '@fontsource/jetbrains-mono/700.css'
import { invoke } from '@tauri-apps/api/core'
import './index.css'
import App from './App.jsx'
import ErrorBoundary from './components/ErrorBoundary.jsx'

// A page that is loading has no sessions yet. After a reload (F5, or Restart on
// the crash screen) the backend still has the last page's: connections, shells
// and tunnels nothing on screen owns any more.
invoke('disconnect_all').catch(() => {})

createRoot(document.getElementById('root')).render(
    <ErrorBoundary fullScreen>
        <App />
    </ErrorBoundary>
)
