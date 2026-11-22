// web/src/main.tsx: open /#advanced for the live screen with the queue, anything else for the basic one
import { createRoot } from "react-dom/client";
import App from "./App";
import AppAdvanced from "./advanced/AppAdvanced";

createRoot(document.getElementById("root")!).render(location.hash === "#advanced" ? <AppAdvanced /> : <App />);
