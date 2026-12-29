import { useState } from "react";
import { addCustomStore, loadCustomStore, removeCustomStore, useCustomStores } from "../customStores";
import { errorText, t } from "../i18n";
import { toast, useStore } from "../store";
import { PanelList, type PanelRow } from "../ui";
import { SettingsContext } from "./SettingsContext";
import { TextPrompt } from "./TextPrompt";

export function AddCustomStore({ onClose }: { onClose: () => void }) {
  return <TextPrompt title={t("Store address")} hint={t("The https address of a catalog.json, or the page or GitHub repository that has it")}
    initial="" maxLength={2048} onDone={(url) => {
      onClose();
      if (!url) return;
      toast(t("Reading the store…"));
      void addCustomStore(url).then((store) => {
        if (store) toast(t("{name} is now in your tabs", { name: store.name }));
      }, (error) => toast(errorText(error), "warn"));
    }} />;
}

export function CustomStoreSettings({ id, onClose }: { id?: string; onClose: () => void }) {
  const store = useCustomStores((state) => state.stores.find((entry) => entry.id === id));
  const catalog = useCustomStores((state) => id ? state.catalogs[id] : undefined);
  const loading = useCustomStores((state) => !!id && state.loading.includes(id));
  const [removing, setRemoving] = useState(false);
  if (!store) return null;
  const rows: PanelRow[] = [
    { id: "custom-store-open", label: t("Open the store"), run: () => { onClose(); useStore.setState({ view: "romstores", detailsId: null }); } },
    { id: "custom-store-reload", label: t("Reload the catalog"), value: loading ? t("Reading the store…") : undefined, disabled: loading,
      run: () => void loadCustomStore(store.id, true) },
    { id: "custom-store-remove", label: t("Remove this store"), detail: t("The games you installed from it stay in your library."), disabled: removing,
      run: () => {
        setRemoving(true);
        void removeCustomStore(store.id).then(onClose, (error) => { setRemoving(false); toast(errorText(error), "warn"); });
      } },
  ];
  return <PanelList title={store.name} rows={rows} themedScroll onClose={onClose}
    context={(item) => <SettingsContext item={{ id: item.id, label: item.label }} />}>
    <div className="aster-panel-heading">
      <p className="aster-linked-folder-path">{store.url}</p>
      {catalog && <p>{t("{n} games", { n: catalog.games.length })}</p>}
    </div>
  </PanelList>;
}
