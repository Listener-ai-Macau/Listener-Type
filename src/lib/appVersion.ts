import packageJson from '../../package.json';

export const APP_VERSION = packageJson.version;
export const APP_VERSION_LABEL = `v${APP_VERSION}`;
export const APP_IS_PRERELEASE = APP_VERSION.includes('-');
export const APP_DOWNLOAD_URL = APP_IS_PRERELEASE
  ? `https://github.com/Listener-ai-Macau/Listener-Type/releases/tag/${APP_VERSION_LABEL}`
  : 'https://github.com/Listener-ai-Macau/Listener-Type/releases/latest';
export const APP_BUILD_NUMBER: string = import.meta.env.VITE_APP_BUILD_NUMBER ?? '';
export const APP_DISPLAY_VERSION_LABEL = `${APP_VERSION_LABEL}${APP_BUILD_NUMBER ? ` · build${APP_BUILD_NUMBER}` : ''}`;
export const APP_SOURCE_REVISION: string = import.meta.env.VITE_APP_SOURCE_REVISION ?? 'development';
