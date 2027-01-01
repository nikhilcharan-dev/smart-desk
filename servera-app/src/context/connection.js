import { createContext, useContext } from "react";

/**
 * Who the app is connected as. The credentials are held only for the lifetime of
 * the session, so tunnels, log streams and split panes can be opened with the
 * same ones used to connect. For a saved profile `password` is empty: it stays
 * in the OS keyring and the backend finds it from `profileId`.
 */
export const NO_CONNECTION = {
    ip: "",
    user: "",
    port: 22,
    password: "",
    privateKey: "",
    proxyJump: "",
    profileId: null,
    profileName: "",
};

export const ConnectionContext = createContext(NO_CONNECTION);

export function useConnection() {
    return useContext(ConnectionContext);
}
