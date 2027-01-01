import { useState } from "react";
import { useTranslation } from "react-i18next";
import {
  BookOpen,
  ChartNoAxesCombined,
  NotebookPen,
  PanelLeft,
  Settings2,
  StickyNote,
  UsersRound,
} from "lucide-react";
import { GeneralSettings } from "./settings/general/GeneralSettings";
import { HistorySettings } from "./settings/history/HistorySettings";
import { CustomWords } from "./settings/CustomWords";
import { SettingsGroup } from "./ui/SettingsGroup";
import { VocabularyLearning } from "./settings/VocabularyLearning";
import { UsageSettings } from "./settings/UsageOverview";
import { QingshuLogo } from "./brand/QingshuLogo";
import { Meetings } from "./meetings/Meetings";
import { QuickNotes } from "./quick-notes/QuickNotes";

const VocabularySettings = () => {
  const { t } = useTranslation();
  return (
    <div className="qs-page space-y-6">
      <VocabularyLearning />
      <SettingsGroup
        title={t("dictation.vocabulary.title")}
        description={t("dictation.vocabulary.description")}
      >
        <CustomWords descriptionMode="inline" grouped />
      </SettingsGroup>
    </div>
  );
};

export const SECTIONS_CONFIG = {
  history: {
    labelKey: "dictation.nav.history",
    icon: NotebookPen,
    component: HistorySettings,
  },
  meetings: {
    labelKey: "meetings.nav",
    icon: UsersRound,
    component: Meetings,
  },
  quickNotes: {
    labelKey: "quickNotes.nav",
    icon: StickyNote,
    component: QuickNotes,
  },
  vocabulary: {
    labelKey: "dictation.nav.vocabulary",
    icon: BookOpen,
    component: VocabularySettings,
  },
  usage: {
    labelKey: "dictation.nav.usage",
    icon: ChartNoAxesCombined,
    component: UsageSettings,
  },
  general: {
    labelKey: "dictation.nav.general",
    icon: Settings2,
    component: GeneralSettings,
  },
} as const;

export type SidebarSection = keyof typeof SECTIONS_CONFIG;

export const Sidebar = ({
  activeSection,
  onSectionChange,
}: {
  activeSection: SidebarSection;
  onSectionChange: (section: SidebarSection) => void;
}) => {
  const { t } = useTranslation();
  const [collapsed, setCollapsed] = useState(false);
  const toggleLabel = t(
    collapsed ? "dictation.expandSidebar" : "dictation.collapseSidebar",
  );
  const item = (id: SidebarSection) => {
    const section = SECTIONS_CONFIG[id];
    const Icon = section.icon;
    return (
      <button
        type="button"
        key={id}
        aria-label={t(section.labelKey)}
        title={t(section.labelKey)}
        aria-current={activeSection === id ? "page" : undefined}
        className={`qs-nav ${activeSection === id ? "qs-nav-active" : ""}`}
        onClick={() => onSectionChange(id)}
      >
        <Icon size={18} aria-hidden="true" />
        <span>{t(section.labelKey)}</span>
      </button>
    );
  };
  return (
    <aside className="qs-sidebar" data-collapsed={collapsed}>
      <div className="qs-brand">
        <QingshuLogo size={37} />
        <span>{t("dictation.productName")}</span>
        <button
          type="button"
          className="qs-info qs-sidebar-toggle"
          aria-label={toggleLabel}
          aria-expanded={!collapsed}
          title={toggleLabel}
          onClick={() => setCollapsed((value) => !value)}
        >
          <PanelLeft size={15} aria-hidden="true" />
        </button>
      </div>
      <nav aria-label={t("dictation.navigation")} className="space-y-1.5">
        {(
          ["history", "meetings", "quickNotes", "vocabulary", "usage"] as const
        ).map(item)}
      </nav>
      <nav aria-label={t("dictation.nav.general")} className="mt-auto pt-8">
        {item("general")}
      </nav>
    </aside>
  );
};
