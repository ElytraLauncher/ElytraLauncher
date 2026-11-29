<script setup lang="ts">
// 本地整合包与既有实例匹配时的更新/新建选择框；Promise 由 store 持有，关闭即取消。
import { computed } from "vue";
import { useI18n } from "vue-i18n";
import AlertDialog from "../common/AlertDialog.vue";
import { modpackChoice, resolveModpackChoice } from "../../store/task/modpack";

const { t } = useI18n();

const loader = computed(() => {
  const info = modpackChoice.inspection;
  if (!info) return "Vanilla";
  if (info.loader) return `${info.loader.kind} ${info.loader.version}`;
  return info.optifine || "Vanilla";
});

const summary = computed(() => {
  const info = modpackChoice.inspection;
  if (!info) return "";
  return t("task.modpack.choice.summary", {
    pack: info.display_name,
    mc: info.mc_version,
    loader: loader.value,
    existing: modpackChoice.existing,
  });
});

const reason = computed(() => {
  switch (modpackChoice.kind) {
    case "source": return t("task.modpack.choice.reasonSource");
    case "name": return t("task.modpack.choice.reasonName");
    default: return t("task.modpack.choice.reasonIdentity");
  }
});

/** 仅同版本/loader 命中时默认“新建”，避免误覆盖成不同整合包。 */
const updatePrimary = computed(() => modpackChoice.kind !== "identity");
</script>

<template>
  <AlertDialog
    :model-value="modpackChoice.open"
    :title="t('task.modpack.choice.title')"
    @update:model-value="resolveModpackChoice(null)"
  >
    <div class="mp-choice">
      <p class="mp-choice-summary">{{ summary }}</p>
      <p class="mp-choice-reason">{{ reason }}</p>
      <p class="mp-choice-hint">{{ t("task.modpack.choice.hint") }}</p>
    </div>
    <template #actions>
      <button class="dialog-btn" @click="resolveModpackChoice(null)">
        {{ t("task.modpack.choice.cancel") }}
      </button>
      <button
        class="dialog-btn"
        :class="{ primary: !updatePrimary }"
        @click="resolveModpackChoice('new')"
      >
        {{ t("task.modpack.choice.new") }}
      </button>
      <button
        class="dialog-btn"
        :class="{ primary: updatePrimary }"
        @click="resolveModpackChoice('update')"
      >
        {{ t("task.modpack.choice.update") }}
      </button>
    </template>
  </AlertDialog>
</template>

<style scoped>
.mp-choice {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 2px;
  font-size: var(--fs-base);
  line-height: 1.6;
  color: var(--text-primary);
}
.mp-choice-summary {
  white-space: pre-line;
  word-break: break-all;
}
.mp-choice-reason,
.mp-choice-hint {
  font-size: var(--fs-sm);
  color: var(--text-secondary);
  word-break: break-all;
}
</style>
