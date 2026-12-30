import type {
  ModelSelection as CursorSdkModelSelection,
  ModelParameterValue,
  SDKModel,
} from "@cursor/sdk";
import type { ModelSelection, ServerProviderModel } from "@ortres/contracts";
import { getProviderOptionCurrentValue } from "@ortres/shared/model";

const PROVIDER_OPTION_TO_CURSOR_SDK_PARAMETER: Readonly<Record<string, string>> = {
  contextWindow: "context",
  fastMode: "fast",
};

function cursorSdkParameterId(providerOptionId: string): string {
  return PROVIDER_OPTION_TO_CURSOR_SDK_PARAMETER[providerOptionId] ?? providerOptionId;
}

// The SDK infers Max Mode from a model list it never refreshes, so pass it from T3's fresher catalog.
function cursorSdkMaxMode(
  sdkModel: SDKModel | undefined,
  params: ReadonlyArray<ModelParameterValue>,
): boolean {
  if (params.length === 0) return false;
  const variants = (sdkModel?.variants ?? []).filter((variant) =>
    params.every((param) =>
      variant.params.some(
        (candidate) =>
          candidate.id.trim() === param.id.trim() && candidate.value.trim() === param.value.trim(),
      ),
    ),
  );
  return variants.length > 0 && variants.every((variant) => variant.isMaxMode === true);
}

export function cursorSdkModelSelection(
  modelSelection: ModelSelection,
  models: ReadonlyArray<ServerProviderModel> = [],
  sdkModels: ReadonlyArray<SDKModel> = [],
): CursorSdkModelSelection {
  const explicit = modelSelection.options ?? [];
  const descriptors =
    models.find((model) => model.slug === modelSelection.model)?.capabilities?.optionDescriptors ??
    [];
  // Some Cursor plans reject runs that leave a catalog parameter unset; T3 keeps Fast off until picked.
  const defaults = descriptors.flatMap((descriptor) => {
    if (explicit.some((option) => option.id === descriptor.id)) return [];
    const value = descriptor.id === "fastMode" ? false : getProviderOptionCurrentValue(descriptor);
    return value === undefined ? [] : [{ id: descriptor.id, value }];
  });
  const params = [...explicit, ...defaults].map((option): ModelParameterValue => ({
    id: cursorSdkParameterId(option.id),
    value: String(option.value),
  }));
  const sdkModel = sdkModels.find(
    (model) => model.id === modelSelection.model || model.aliases?.includes(modelSelection.model),
  );
  return {
    id: modelSelection.model === "auto" ? "default" : modelSelection.model,
    ...(params.length === 0 ? {} : { params }),
    ...(cursorSdkMaxMode(sdkModel, params) ? { maxMode: true } : {}),
  };
}
