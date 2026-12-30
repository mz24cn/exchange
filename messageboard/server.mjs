import crypto from 'node:crypto';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import http from 'node:http';
import path from 'node:path';
import { parse as parseForm } from 'node:querystring';

const config = {
  host: process.env.HOST || '127.0.0.1',
  port: Number(process.env.PORT || 8091),
  dataDir: process.env.DATA_DIR || './data',
  adminUser: process.env.ADMIN_USER || 'admin',
  adminPassword: process.env.ADMIN_PASSWORD || '',
  publicTitle: process.env.PUBLIC_TITLE || '留言板',
  publicTitleEn: process.env.PUBLIC_TITLE_EN || '',
  sessionName: process.env.SESSION_NAME || 'mb_sid',
  langCookieName: process.env.LANG_COOKIE_NAME || 'mb_lang',
  sessionTtlMs: Number(process.env.SESSION_TTL_MS || 7 * 24 * 60 * 60 * 1000),
  timezone: process.env.DISPLAY_TIMEZONE || 'Asia/Shanghai',
  maxFormBodyBytes: Number(process.env.MAX_FORM_BODY_BYTES || 64 * 1024),
  maxImageBodyBytes: Number(process.env.MAX_IMAGE_BODY_BYTES || 8 * 1024 * 1024),
  maxImageBytes: Number(process.env.MAX_IMAGE_BYTES || 5 * 1024 * 1024),
  maxImagesPerMessage: Number(process.env.MAX_IMAGES_PER_MESSAGE || 6),
};

if (!config.adminPassword) {
  console.error('ADMIN_PASSWORD is required');
  process.exit(1);
}

const statePath = path.join(config.dataDir, 'state.json');
const uploadDir = path.join(config.dataDir, 'uploads');
const uploadIdPattern = /^[a-f0-9]{32}$/;
const sessions = new Map();
const rateLimit = new Map();

let state = createState();
let saveQueued = false;
let saveChain = Promise.resolve();

/* --------------------------------------------------------------------------
 * 频道（版面）：彼此独立显示，各自有 logo。
 * 默认频道挂在 /，其余频道挂在 /c/<id>；地址栏 #agentsvc 会切到对应频道。
 * 名称与 logo 可用 CHANNEL_<ID>_NAME / CHANNEL_<ID>_NAME_EN / CHANNEL_<ID>_LOGO 覆盖。
 * ------------------------------------------------------------------------ */
const CHANNELS = [
  { id: 'inf3', slug: 'inf3', name: '无问西东', nameEn: 'Wuwenxidong', logo: '☯️', blurb: '平台与使用问题' },
  { id: 'agentsvc', slug: 'agentsvc', name: '玲珑', nameEn: 'Linglong', logo: '💎', blurb: 'Agent 服务' },
];

for (const channel of CHANNELS) {
  const prefix = `CHANNEL_${channel.id.toUpperCase()}`;
  channel.name = process.env[`${prefix}_NAME`] || channel.name;
  channel.nameEn = process.env[`${prefix}_NAME_EN`] || channel.nameEn;
  channel.logo = process.env[`${prefix}_LOGO`] || channel.logo;
}

const DEFAULT_CHANNEL = CHANNELS[0].id;

function channelExists(id) {
  return CHANNELS.some((channel) => channel.id === id);
}

function channelOf(id) {
  const value = String(id || '');
  return CHANNELS.find((channel) => channel.id === value || channel.slug === value) || CHANNELS.find((channel) => channel.id === DEFAULT_CHANNEL);
}

function channelName(channel, lang) {
  return lang === 'en' ? channel.nameEn : channel.name;
}

// 默认频道保持在 /，其余频道用 /c/<id>，这样旧地址（/）和旧数据都不受影响。
function channelPath(channelId) {
  const channel = channelOf(channelId);
  return channel.id === DEFAULT_CHANNEL ? '/' : `/c/${channel.id}`;
}

function channelLink(channelId, activeChannelId, lang) {
  const channel = channelOf(channelId);
  const active = channel.id === activeChannelId ? ' active' : '';
  return `<a class="board${active}" href="${attr(channelPath(channel.id))}#/${channel.slug}" title="${attr(channelName(channel, lang))}"${active ? ' aria-current="page"' : ''}><span class="board-logo">${channel.logo}</span><span class="board-name">${esc(channelName(channel, lang))}</span></a>`;
}

function boardNav(activeChannelId, lang) {
  const active = channelOf(activeChannelId).id;
  return `<div class="boards" role="navigation" aria-label="${attr('boards')}">${CHANNELS.map((channel) => channelLink(channel.id, active, lang)).join('')}</div>`;
}

/* --------------------------------------------------------------------------
 * 顶栏外链：排在颜色切换按钮之前的两条链接（站名 + 副标语）。
 * BRAND_LINKS / BRAND_LINKS_EN 用 `名称 - 副标语|URL;名称 - 副标语|URL` 覆盖，
 * 「 - 副标语」可以省掉（整段当站名）；URL 必须是 http(s)。
 * ------------------------------------------------------------------------ */
const DEFAULT_BRAND_LINKS = [
  {
    label: '无问西东 - 算力置换，昼夜相援',
    labelEn: 'Wuwenxidong - swap compute, day aids night',
    url: 'https://x.ei.ac.cn/',
  },
  {
    label: '玲珑AgentService - 一处推理，处处执行',
    labelEn: 'Linglong AgentService - infer once, run anywhere',
    url: 'https://github.com/mz24cn/agents',
  },
];

function parseBrandLinks(raw) {
  const links = [];
  for (const piece of String(raw || '').split(';')) {
    const item = piece.trim();
    const at = item.lastIndexOf('|');
    if (at <= 0) continue;
    const label = item.slice(0, at).trim();
    const url = item.slice(at + 1).trim();
    if (!label || !/^https?:\/\//i.test(url)) continue;
    links.push({ label, url });
  }
  return links;
}

const BRAND_LINKS = process.env.BRAND_LINKS
  ? parseBrandLinks(process.env.BRAND_LINKS)
  : DEFAULT_BRAND_LINKS;
const BRAND_LINKS_EN = parseBrandLinks(process.env.BRAND_LINKS_EN);

function brandLinksFor(lang) {
  if (lang === 'en' && BRAND_LINKS_EN.length) return BRAND_LINKS_EN;
  return BRAND_LINKS;
}

function brandLinkLabel(link, lang) {
  if (lang === 'en' && !BRAND_LINKS_EN.length && link.labelEn) return link.labelEn;
  return link.label;
}

function brandLinksHtml(lang) {
  const items = brandLinksFor(lang).map((link) => {
    const label = brandLinkLabel(link, lang);
    const at = label.indexOf(' - ');
    const name = at > 0 ? label.slice(0, at) : label;
    const tag = at > 0 ? label.slice(at + 3) : '';
    return `<a class="ext" href="${attr(link.url)}" target="_blank" rel="noopener noreferrer" title="${attr(label)}">`
      + `<span class="ext-name">${esc(name)}</span>${tag ? `<span class="ext-tag">${esc(tag)}</span>` : ''}</a>`;
  });
  return `<nav class="ext-links" aria-label="${attr(t(lang, 'ext_links'))}">${items.join('')}</nav>`;
}

const CONTACT_FIELDS = [
  { name: 'email', input: 'contact_email', max: 160, re: /^[^\s@]+@[^\s@]+\.[^\s@]+$/ },
  { name: 'phone', input: 'contact_phone', max: 40, re: /^[+]?[0-9()\- ]{5,40}$/ },
  { name: 'wechat', input: 'contact_wechat', max: 80, re: /^[\p{L}\p{N} ._-]{1,80}$/u },
  { name: 'qq', input: 'contact_qq', max: 20, re: /^[1-9][0-9]{4,11}$/ },
  { name: 'alipay', input: 'contact_alipay', max: 160, re: /^[^\u0000-\u001f]{1,160}$/ },
];

const SUBMITTER_TOKEN_RE = /^[A-Za-z0-9_-]{8,128}$/;

function createState() {
  return {
    schema: 4,
    nextId: 1,
    messages: [],
  };
}

async function loadState() {
  try {
    const raw = await fsp.readFile(statePath, 'utf8');
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || !Array.isArray(parsed.messages)) {
      throw new Error('invalid state shape');
    }
    state = {
      schema: 4,
      nextId: Number(parsed.nextId) || 1,
      messages: parsed.messages.map(normalizeMessage).filter(Boolean),
    };
  } catch (error) {
    if (error && error.code === 'ENOENT') return;
    console.error('failed to load state', error);
    const stamp = new Date().toISOString().replace(/[:.]/g, '-');
    try {
      await fsp.rename(statePath, `${statePath}.corrupt.${stamp}`);
    } catch {
      // ignore
    }
  }
}

function normalizeMessage(message) {
  if (!message || typeof message !== 'object') return null;
  const id = Number(message.id) || 0;
  if (!id) return null;
  const status = ['pending', 'approved', 'rejected', 'deleted'].includes(message.status)
    ? message.status
    : 'pending';
  const contacts = normalizeContacts(message.contacts, message.contact);
  return {
    id,
    channel: channelOf(message.channel).id,
    createdAt: typeof message.createdAt === 'string' ? message.createdAt : new Date(0).toISOString(),
    updatedAt: typeof message.updatedAt === 'string' ? message.updatedAt : new Date(0).toISOString(),
    reviewedAt: typeof message.reviewedAt === 'string' ? message.reviewedAt : null,
    name: clean(message.name, 80),
    contacts,
    contactHash: contactHash(contacts),
    question: clean(message.question, 4000),
    answer: clean(message.answer, 4000),
    answerVisible: Boolean(message.answerVisible),
    featured: Boolean(message.featured),
    attachments: normalizeAttachmentIds(message.attachments),
    status,
    clientIp: clean(message.clientIp, 128),
    userAgent: cleanUserAgent(message.userAgent),
    submitterId: clean(message.submitterId, 32),
  };
}

function emptyContacts() {
  return { email: '', phone: '', wechat: '', qq: '', alipay: '' };
}

function normalizeContacts(contacts, legacyContact) {
  const source = contacts && typeof contacts === 'object' ? contacts : {};
  const out = emptyContacts();
  const legacy = String(legacyContact || '').trim();
  if (!Object.keys(source).some((key) => CONTACT_FIELDS.some((field) => field.name === key))) {
    Object.assign(out, inferLegacyContact(legacy));
  }
  for (const field of CONTACT_FIELDS) {
    out[field.name] = clean(source[field.name] ?? out[field.name] ?? '', field.max);
  }
  return out;
}

function inferLegacyContact(value) {
  if (!value) return emptyContacts();
  const text = value.trim();
  if (/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(text)) return { ...emptyContacts(), email: text };
  if (/^[+]?[0-9()\- ]{5,40}$/.test(text)) return { ...emptyContacts(), phone: text };
  if (/^[1-9][0-9]{4,11}$/.test(text)) return { ...emptyContacts(), qq: text };
  return { ...emptyContacts(), wechat: clean(text, 80) };
}

function cleanUserAgent(value) {
  return String(value ?? '').replace(/[\r\n\t]+/g, ' ').replace(/\s+/g, ' ').trim().slice(0, 400);
}

function contactHash(contacts) {
  const canonical = CONTACT_FIELDS.map((field) => `${field.name}:${String(contacts[field.name] || '').toLowerCase()}`).join('|');
  if (!CONTACT_FIELDS.some((field) => contacts[field.name])) return '';
  return crypto.createHash('sha256').update(canonical).digest('hex').slice(0, 12);
}

function hasAnyContact(contacts) {
  return CONTACT_FIELDS.some((field) => Boolean(contacts[field.name]));
}

function contactSearchText(contacts) {
  return CONTACT_FIELDS.map((field) => contacts[field.name]).join(' ');
}

function readContactFields(body) {
  const out = emptyContacts();
  for (const field of CONTACT_FIELDS) {
    const raw = single(body[field.input]);
    const value = clean(raw, field.max);
    if (value && !field.re.test(value)) {
      return { ok: false, field: field.name };
    }
    out[field.name] = value;
  }
  return { ok: true, contacts: out };
}

function hashSubmitterToken(value) {
  const token = String(single(value) ?? '').trim();
  if (!SUBMITTER_TOKEN_RE.test(token)) return '';
  return crypto.createHash('sha256').update(token).digest('hex').slice(0, 12);
}

function normalizeAttachmentIds(ids) {
  if (!Array.isArray(ids)) return [];
  return [...new Set(ids.filter((id) => typeof id === 'string' && uploadIdPattern.test(id)))].slice(
    0,
    config.maxImagesPerMessage
  );
}

function save() {
  saveQueued = true;
  saveChain = saveChain.then(async () => {
    saveQueued = false;
    const snapshot = `${JSON.stringify(state, null, 2)}\n`;
    const tmp = `${statePath}.tmp`;
    await fsp.mkdir(path.dirname(statePath), { recursive: true });
    await fsp.writeFile(tmp, snapshot, 'utf8');
    await fsp.rename(tmp, statePath);
  }).catch((error) => {
    console.error('failed to save state', error);
  });
  return saveChain;
}

function clean(value, maxLength) {
  return String(value ?? '')
    .replace(/\r\n/g, '\n')
    .replace(/\r/g, '\n')
    .trim()
    .slice(0, maxLength);
}

function token(bytes = 32) {
  return crypto.randomBytes(bytes).toString('base64url');
}

function safeEqual(a, b) {
  const ha = crypto.createHash('sha256').update(String(a ?? '')).digest();
  const hb = crypto.createHash('sha256').update(String(b ?? '')).digest();
  return crypto.timingSafeEqual(ha, hb);
}

function parseCookies(header) {
  const out = Object.create(null);
  for (const part of String(header || '').split(';')) {
    const index = part.indexOf('=');
    if (index < 0) continue;
    const name = part.slice(0, index).trim();
    const value = part.slice(index + 1).trim();
    if (name) out[name] = decodeURIComponent(value);
  }
  return out;
}

function isSecure(req) {
  const proto = first(req.headers['x-forwarded-proto']) || '';
  if (proto.toLowerCase() === 'https') return true;
  return Boolean(req.socket && req.socket.encrypted);
}

function first(value) {
  return Array.isArray(value) ? value[0] : value;
}

function single(value) {
  if (Array.isArray(value)) return value[0] ?? '';
  return value ?? '';
}

function isLocalSocket(req) {
  const addr = String(req.socket?.remoteAddress || '');
  return addr === '127.0.0.1' || addr === '::1' || addr === '::ffff:127.0.0.1';
}

function clientIp(req) {
  const remote = String(req.socket?.remoteAddress || 'unknown');
  const realIp = String(first(req.headers['x-real-ip']) || '').trim();
  const forwardedFor = String(first(req.headers['x-forwarded-for']) || '').trim();
  if (isLocalSocket(req)) {
    if (realIp) return clean(realIp, 128);
    if (forwardedFor) {
      const parts = forwardedFor.split(',').map((item) => item.trim()).filter(Boolean);
      const last = parts[parts.length - 1] || '';
      if (last) return clean(last, 128);
    }
  }
  return clean(remote, 128);
}

function sameOrigin(req) {
  const origin = first(req.headers.origin) || '';
  if (!origin) return false;
  try {
    const url = new URL(origin);
    return url.host === first(req.headers.host);
  } catch {
    return false;
  }
}

function ensureSession(req, res) {
  const cookies = parseCookies(req.headers.cookie);
  let id = cookies[config.sessionName] || '';
  let session = sessions.get(id);
  const now = Date.now();

  if (!session || Number(session.expiresAt) < now) {
    if (id) sessions.delete(id);
    id = token(32);
    session = {
      id,
      csrf: token(32),
      admin: false,
      createdAt: now,
      expiresAt: now + config.sessionTtlMs,
    };
    sessions.set(id, session);
    const flags = `Path=/; HttpOnly; SameSite=Lax${isSecure(req) ? '; Secure' : ''}`;
    appendHeader(res, 'Set-Cookie', `${config.sessionName}=${id}; ${flags}`);
  }

  req.session = session;
  return session;
}

/* --------------------------------------------------------------------------
 * 语言：优先 cookie，其次 ?lang=，再次 Accept-Language，最后中文。
 * 服务端直接按语言渲染，切换语言后整页即为该语言（客户端只负责写 cookie）。
 * ------------------------------------------------------------------------ */
const LANGS = ['zh', 'en'];

function normalizeLang(value) {
  const lang = String(value || '').trim().toLowerCase();
  if (lang === 'en' || lang.startsWith('en')) return 'en';
  return 'zh';
}

function langFromAcceptHeader(header) {
  const value = String(first(header) || '');
  if (!value) return '';
  for (const part of value.split(',')) {
    const tag = part.split(';')[0].trim().toLowerCase();
    if (!tag) continue;
    if (tag.startsWith('zh')) return 'zh';
    if (tag.startsWith('en')) return 'en';
  }
  return '';
}

function resolveLang(req, url) {
  const query = normalizeLang(url.searchParams.get('lang'));
  if (url.searchParams.get('lang')) return query;
  const cookies = parseCookies(req.headers.cookie);
  const cookie = String(cookies[config.langCookieName] || '').trim();
  if (cookie) return normalizeLang(cookie);
  const accept = langFromAcceptHeader(req.headers['accept-language']);
  if (accept) return accept;
  return 'zh';
}

function rememberLang(req, res, lang) {
  const maxAge = 365 * 24 * 60 * 60;
  const flags = `Path=/; Max-Age=${maxAge}; SameSite=Lax${isSecure(req) ? '; Secure' : ''}`;
  appendHeader(res, 'Set-Cookie', `${config.langCookieName}=${lang}; ${flags}`);
}

function t(lang, key, vars) {
  const table = I18N[lang] || I18N.zh;
  let value = table[key];
  if (value === undefined) value = I18N.zh[key];
  if (value === undefined) return '';
  if (vars) {
    for (const [name, replacement] of Object.entries(vars)) {
      value = value.replace(`{${name}}`, String(replacement));
    }
  }
  return value;
}

// 站名「留言板」三个字也跟着界面语言走：中文取 PUBLIC_TITLE，英文取
// PUBLIC_TITLE_EN；没配英文就用房表里的 board_subtitle，不再把中文硬贴到英文页面上。
function siteTitle(lang) {
  if (lang === 'en') return config.publicTitleEn || t('en', 'board_subtitle');
  return config.publicTitle;
}

function appendHeader(res, name, value) {
  const current = res.getHeader(name);
  if (!current) {
    res.setHeader(name, value);
    return;
  }
  if (Array.isArray(current)) {
    res.setHeader(name, [...current, value]);
  } else {
    res.setHeader(name, [String(current), value]);
  }
}

function sendHtml(res, status, html) {
  res.writeHead(status, {
    'content-type': 'text/html; charset=utf-8',
    'x-content-type-options': 'nosniff',
    'referrer-policy': 'same-origin',
    'content-security-policy':
      "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; base-uri 'self'; frame-ancestors 'self'; form-action 'self'",
  });
  res.end(res.req && res.req.method === 'HEAD' ? undefined : html);
}

function sendJson(res, status, value) {
  const body = JSON.stringify(value);
  res.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'x-content-type-options': 'nosniff',
    'referrer-policy': 'same-origin',
    'content-length': Buffer.byteLength(body),
  });
  res.end(res.req && res.req.method === 'HEAD' ? undefined : body);
}

function redirect(res, location) {
  res.writeHead(303, { location, 'content-type': 'text/plain; charset=utf-8' });
  res.end('Redirecting');
}

async function readBody(req, limit = config.maxFormBodyBytes) {
  const length = Number(req.headers['content-length'] || 0);
  if (length > limit) {
    const error = new Error('body too large');
    error.status = 413;
    throw error;
  }

  const chunks = [];
  let total = 0;
  for await (const chunk of req) {
    total += chunk.length;
    if (total > limit) {
      const error = new Error('body too large');
      error.status = 413;
      throw error;
    }
    chunks.push(chunk);
  }

  const raw = Buffer.concat(chunks).toString('utf8');
  const contentType = String(req.headers['content-type'] || '').toLowerCase();
  if (contentType.includes('application/json')) {
    return JSON.parse(raw || '{}');
  }
  return parseForm(raw);
}

function esc(value) {
  return String(value ?? '').replace(/[&<>"']/g, (ch) => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;',
  })[ch]);
}

function uploadMarkdownRegex() {
  return /!\[[^\]]*\]\(\/uploads\/([a-f0-9]{32})\)/g;
}

function extractUploadIds(...texts) {
  const ids = new Set();
  for (const text of texts) {
    const re = uploadMarkdownRegex();
    let match;
    while ((match = re.exec(String(text || ''))) !== null) {
      ids.add(match[1]);
    }
  }
  return [...ids].filter((id) => uploadIdPattern.test(id)).slice(0, config.maxImagesPerMessage);
}

function sanitizeUploadMarkdown(value, allowedIds) {
  const allowed = new Set(allowedIds);
  return String(value || '').replace(uploadMarkdownRegex(), (full, id) => (allowed.has(id) ? full : ''));
}

function renderRich(value, allowedIds = []) {
  const allowed = new Set(allowedIds);
  const stripped = sanitizeUploadMarkdown(clean(value, 8000), allowed);
  return esc(stripped)
    .replace(uploadMarkdownRegex(), (_full, id) => `<img src="/uploads/${esc(id)}" alt="" loading="lazy">`)
    .replace(/\n/g, '<br>');
}

function attr(value) {
  return esc(value).replace(/\n/g, ' ');
}

function formatTime(value, lang) {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return '';
  try {
    return new Intl.DateTimeFormat(lang === 'en' ? 'en-GB' : 'zh-CN', {
      timeZone: config.timezone,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
    }).format(date).replace(/\./g, '-');
  } catch {
    return date.toISOString().replace('T', ' ').slice(0, 16);
  }
}

function statusLabel(status, lang) {
  return t(lang, `status_${status}`) || status;
}

function uploadMetaPath(id) {
  return path.join(uploadDir, `${id}.json`);
}

function uploadFilePath(id, mime) {
  const ext = {
    'image/png': 'png',
    'image/jpeg': 'jpg',
    'image/gif': 'gif',
    'image/webp': 'webp',
  }[mime];
  if (!uploadIdPattern.test(id) || !ext) return null;
  return path.join(uploadDir, `${id}.${ext}`);
}

async function readUploadMeta(id) {
  if (!uploadIdPattern.test(id)) return null;
  try {
    const raw = await fsp.readFile(uploadMetaPath(id), 'utf8');
    const parsed = JSON.parse(raw);
    if (!parsed || parsed.id !== id || !uploadIdPattern.test(parsed.id)) return null;
    return parsed;
  } catch (error) {
    if (error && error.code === 'ENOENT') return null;
    console.error('failed to read upload meta', error);
    return null;
  }
}

async function writeUploadMeta(meta) {
  await fsp.mkdir(uploadDir, { recursive: true });
  const tmp = `${uploadMetaPath(meta.id)}.tmp`;
  await fsp.writeFile(tmp, JSON.stringify(meta, null, 2), 'utf8');
  await fsp.rename(tmp, uploadMetaPath(meta.id));
}

async function deleteUpload(id) {
  const meta = await readUploadMeta(id);
  const file = meta ? uploadFilePath(id, meta.mime) : null;
  if (file) {
    try {
      await fsp.unlink(file);
    } catch (error) {
      if (error && error.code !== 'ENOENT') console.error('failed to delete upload file', error);
    }
  }
  try {
    await fsp.unlink(uploadMetaPath(id));
  } catch (error) {
    if (error && error.code !== 'ENOENT') console.error('failed to delete upload meta', error);
  }
}

function sniffImageType(buffer) {
  if (buffer.length >= 8) {
    const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
    if (buffer.subarray(0, 8).equals(png)) return { mime: 'image/png' };
  }
  if (buffer.length >= 3 && buffer[0] === 0xff && buffer[1] === 0xd8 && buffer[2] === 0xff) {
    return { mime: 'image/jpeg' };
  }
  if (buffer.length >= 6) {
    const header = buffer.subarray(0, 6).toString('latin1');
    if (header === 'GIF87a' || header === 'GIF89a') return { mime: 'image/gif' };
  }
  if (buffer.length >= 12) {
    const riff = buffer.subarray(0, 4).toString('latin1');
    const webp = buffer.subarray(8, 12).toString('latin1');
    if (riff === 'RIFF' && webp === 'WEBP') return { mime: 'image/webp' };
  }
  return null;
}

async function saveUpload(dataUrl, name) {
  const match = /^data:image\/[a-z0-9.+-]+;base64,(.+)$/i.exec(String(dataUrl || ''));
  if (!match) {
    const error = new Error('invalid_image');
    error.status = 400;
    throw error;
  }

  const bytes = Buffer.from(match[1], 'base64');
  if (!bytes.length) {
    const error = new Error('invalid_image');
    error.status = 400;
    throw error;
  }
  if (bytes.length > config.maxImageBytes) {
    const error = new Error('too_large');
    error.status = 413;
    throw error;
  }

  const type = sniffImageType(bytes);
  if (!type) {
    const error = new Error('unsupported_image');
    error.status = 415;
    throw error;
  }

  const id = crypto.randomBytes(16).toString('hex');
  const file = uploadFilePath(id, type.mime);
  if (!file) {
    const error = new Error('invalid_image');
    error.status = 400;
    throw error;
  }

  await fsp.mkdir(uploadDir, { recursive: true });
  await fsp.writeFile(file, bytes);
  const meta = {
    id,
    mime: type.mime,
    size: bytes.length,
    name: clean(name, 160),
    uploadedAt: new Date().toISOString(),
    usedBy: null,
  };
  await writeUploadMeta(meta);
  return meta;
}

async function claimMessageUploads(message, texts) {
  const referenced = extractUploadIds(...texts);
  const valid = [];
  for (const id of referenced) {
    const meta = await readUploadMeta(id);
    if (!meta) continue;
    if (meta.usedBy && meta.usedBy !== String(message.id)) continue;
    meta.usedBy = String(message.id);
    await writeUploadMeta(meta);
    valid.push(id);
  }
  const validSet = new Set(valid);
  for (const id of normalizeAttachmentIds(message.attachments)) {
    if (!validSet.has(id)) await deleteUpload(id);
  }
  message.attachments = valid;
  return valid;
}

async function prepareMessageUploads(message) {
  const rawQuestion = clean(message.question, 4000);
  const rawAnswer = clean(message.answer, 4000);
  const allowed = await claimMessageUploads(message, [rawQuestion, rawAnswer]);
  message.question = sanitizeUploadMarkdown(rawQuestion, allowed).trim();
  message.answer = sanitizeUploadMarkdown(rawAnswer, allowed).trim();
  return allowed;
}

async function cleanupUploads() {
  try {
    await fsp.mkdir(uploadDir, { recursive: true });
    const entries = await fsp.readdir(uploadDir);
    const now = Date.now();
    for (const entry of entries) {
      if (!entry.endsWith('.json')) continue;
      const id = entry.replace(/\.json$/, '');
      const meta = await readUploadMeta(id);
      if (!meta || !uploadIdPattern.test(id)) continue;
      const used = Boolean(meta.usedBy);
      if (used) {
        const message = state.messages.find((item) => String(item.id) === String(meta.usedBy));
        if (message && message.attachments.includes(id)) continue;
      }
      const age = now - Date.parse(meta.uploadedAt || '');
      if (Number.isFinite(age) && age > 24 * 60 * 60 * 1000) {
        await deleteUpload(id);
      }
    }
  } catch (error) {
    console.error('upload cleanup failed', error);
  }
}

// 彻底删除一条留言时，把它占用的上传图片一并抹掉：attachments 里的是显式引用，
// 再扫一遍 meta.usedBy 兜住正文里引用过但没进 attachments 的图，别在磁盘上留孤儿。
async function purgeMessageUploads(message) {
  const ids = new Set(normalizeAttachmentIds(message.attachments));
  try {
    await fsp.mkdir(uploadDir, { recursive: true });
    for (const entry of await fsp.readdir(uploadDir)) {
      if (!entry.endsWith('.json')) continue;
      const id = entry.replace(/\.json$/, '');
      if (!uploadIdPattern.test(id)) continue;
      const meta = await readUploadMeta(id);
      if (meta && String(meta.usedBy) === String(message.id)) ids.add(id);
    }
  } catch (error) {
    if (error && error.code !== 'ENOENT') console.error('failed to scan uploads for purge', error);
  }
  for (const id of ids) await deleteUpload(id);
  message.attachments = [];
  return ids.size;
}

/* --------------------------------------------------------------------------
 * 文案表：zh / en 两套，服务端渲染时直接取用。
 * ------------------------------------------------------------------------ */
const I18N = {
  zh: {
    board_subtitle: '留言板',
    ext_links: '相关链接',
    admin: '管理员',
    admin_title: '管理',
    admin_login: '管理员登录',
    public_page: '公开页',
    logout: '退出',
    username: '用户名',
    password: '密码',
    login: '登录',
    theme: '主题',
    language: '语言',
    theme_auto: '自动',
    theme_light: '浅色',
    theme_dark: '深色',
    featured: '精选回答',
    all_messages: '全部留言',
    leave: '我要留言',
    name: '称呼（选填）',
    contact: '联系方式（均选填，仅管理员可见）',
    contact_email: '邮箱（选填）',
    contact_phone: '手机（选填）',
    contact_wechat: '微信（选填）',
    contact_qq: 'QQ（选填）',
    contact_alipay: '支付宝（选填）',
    contact_note: '联系方式均选填。未填写时，浏览器本地标识、提交 IP 与浏览器 UA 仅用于防刷和来源识别。',
    identity: '本地标识',
    ip: 'IP',
    ua: '浏览器',
    submitted_from: '来源：',
    question: '留言 / 问题',
    submit: '提交',
    review_note: '留言需经管理员审核后显示。回答被选中时会显示在页面上。',
    paste_hint: '支持在输入框内直接 Ctrl+V 粘贴图片。',
    answer_label: '回答',
    anonymous: '匿名',
    no_public: '暂无已公开的留言。',
    no_messages: '暂无留言。',
    search: '搜索',
    title_placeholder: '搜索内容、联系信息',
    status_all: '全部',
    status_pending: '待审核',
    status_approved: '已显示',
    status_rejected: '已隐藏',
    status_deleted: '已删除',
    featured_tab: '精选',
    all_boards: '全部频道',
    board_label: '频道',
    messages_count: '{count} 条',
    submitted: '提交：',
    updated: '更新：',
    name_field: '称呼',
    question_field: '留言',
    answer_field: '管理员回答',
    answer_visible: '显示回答',
    featured_checkbox: '精选到 FAQ',
    save: '保存',
    show: '显示',
    hide: '隐藏',
    restore: '恢复为已显示',
    delete: '删除',
    delete_confirm: '删除这条留言？',
    purge: '彻底删除',
    purge_confirm: '彻底删除这条留言？正文、联系方式、本地标识和图片会被抹掉，且无法恢复。',
    not_found_title: '未找到',
    not_found: '未找到页面',
    bad_request_title: '请求无效',
    back_home: '返回首页',
    back: '返回',
    server_error: '服务器错误',
    server_error_note: '请稍后再试。',
    interface_language: '界面语言',
    notice_thanks: '留言已提交，审核通过后会显示。',
    notice_error: '提交失败，请填写留言内容。',
    notice_saved: '已保存。',
    notice_approved: '已显示。',
    notice_rejected: '已隐藏。',
    notice_restored: '已恢复。',
    notice_deleted: '已删除。',
    notice_purged: '已彻底删除，无法恢复。',
    notice_purge_blocked: '只有「已删除」的留言才能彻底删除，请先点删除。',
    notice_invalid_credentials: '用户名或密码错误。',
    notice_not_logged_in: '请先登录。',
    notice_invalid_contact: '联系方式格式不正确，请检查邮箱、手机、QQ 等字段。',
    notice_lang: '语言已切换。',
  },
  en: {
    board_subtitle: 'Message Board',
    ext_links: 'Related links',
    admin: 'Admin',
    admin_title: 'Admin',
    admin_login: 'Admin sign in',
    public_page: 'Public page',
    logout: 'Sign out',
    username: 'Username',
    password: 'Password',
    login: 'Sign in',
    theme: 'Theme',
    language: 'Language',
    theme_auto: 'Auto',
    theme_light: 'Light',
    theme_dark: 'Dark',
    featured: 'Selected answers',
    all_messages: 'All messages',
    leave: 'Leave a message',
    name: 'Name (optional)',
    contact: 'Contact (all optional, admins only)',
    contact_email: 'Email (optional)',
    contact_phone: 'Mobile (optional)',
    contact_wechat: 'WeChat (optional)',
    contact_qq: 'QQ (optional)',
    contact_alipay: 'Alipay (optional)',
    contact_note: 'All contact fields are optional. If left empty, a local browser ID, submit IP, and User-Agent are recorded for abuse control and source identification.',
    identity: 'Local ID',
    ip: 'IP',
    ua: 'Browser',
    submitted_from: 'Source:',
    question: 'Message / question',
    submit: 'Submit',
    review_note: 'Messages are displayed after admin review. Selected answers appear on the page.',
    paste_hint: 'Paste images directly into the text box with Ctrl+V.',
    answer_label: 'Answer',
    anonymous: 'Anonymous',
    no_public: 'No public messages yet.',
    no_messages: 'No messages.',
    search: 'Search',
    title_placeholder: 'Search content or contact info',
    status_all: 'All',
    status_pending: 'Pending',
    status_approved: 'Visible',
    status_rejected: 'Hidden',
    status_deleted: 'Deleted',
    featured_tab: 'Featured',
    all_boards: 'All boards',
    board_label: 'Board',
    messages_count: '{count} msgs',
    submitted: 'Submitted:',
    updated: 'Updated:',
    name_field: 'Name',
    question_field: 'Message',
    answer_field: 'Admin answer',
    answer_visible: 'Show answer',
    featured_checkbox: 'Feature in FAQ',
    save: 'Save',
    show: 'Show',
    hide: 'Hide',
    restore: 'Restore',
    delete: 'Delete',
    delete_confirm: 'Delete this message?',
    purge: 'Purge permanently',
    purge_confirm: 'Purge this message for good? Its text, contacts, local identifier and images are erased and cannot be restored.',
    not_found_title: 'Not found',
    not_found: 'Page not found',
    bad_request_title: 'Invalid request',
    back_home: 'Back to home',
    back: 'Back',
    server_error: 'Server error',
    server_error_note: 'Please try again later.',
    interface_language: 'Interface language',
    notice_thanks: 'Message submitted. It will appear after review.',
    notice_error: 'Submission failed. Please enter a message.',
    notice_saved: 'Saved.',
    notice_approved: 'Shown.',
    notice_rejected: 'Hidden.',
    notice_restored: 'Restored.',
    notice_deleted: 'Deleted.',
    notice_purged: 'Purged permanently; it cannot be restored.',
    notice_purge_blocked: 'Only messages already marked deleted can be purged. Use Delete first.',
    notice_invalid_credentials: 'Invalid username or password.',
    notice_not_logged_in: 'Please sign in first.',
    notice_invalid_contact: 'One or more contact fields are invalid. Please check email, mobile, QQ, etc.',
    notice_lang: 'Language switched.',
  },
};

// 客户端上传提示（图片粘贴等异步反馈）
const CLIENT_KEYS = [
  'uploading',
  'uploaded',
  'too_many',
  'too_large',
  'not_image',
  'upload_failed',
  'invalid_image',
  'unsupported_image',
  'csrf_failed',
  'rate_limited',
  'delete_confirm',
];

const zh = I18N.zh;
const en = I18N.en;
zh.uploading = '图片上传中…';
en.uploading = 'Uploading image…';
zh.uploaded = '图片已插入';
en.uploaded = 'Image inserted';
zh.too_many = `每则留言最多 ${config.maxImagesPerMessage} 张图片。`;
en.too_many = `At most ${config.maxImagesPerMessage} images per message.`;
zh.too_large = `图片过大，最大 ${Math.round(config.maxImageBytes / 1024 / 1024)}MB。`;
en.too_large = `Image is too large; max ${Math.round(config.maxImageBytes / 1024 / 1024)}MB.`;
zh.not_image = '只能粘贴图片。';
en.not_image = 'Only images can be pasted.';
zh.upload_failed = '图片上传失败。';
en.upload_failed = 'Image upload failed.';
zh.invalid_image = '图片格式无效。';
en.invalid_image = 'Invalid image format.';
zh.unsupported_image = '只支持 PNG、JPEG、GIF、WebP。';
en.unsupported_image = 'Only PNG, JPEG, GIF, and WebP are supported.';
zh.csrf_failed = '会话已过期，请刷新页面重试。';
en.csrf_failed = 'Session expired. Refresh and try again.';
zh.rate_limited = '操作太频繁，请稍后再试。';
en.rate_limited = 'Too many operations. Try again later.';

const NOTICE_KEYS = [
  'thanks',
  'error',
  'saved',
  'approved',
  'rejected',
  'restored',
  'deleted',
  'purged',
  'purge_blocked',
  'invalid_credentials',
  'not_logged_in',
  'invalid_contact',
  'lang',
];

function noticeStatus(key) {
  const value = String(key || '');
  return NOTICE_KEYS.includes(value) ? value : '';
}

function noticeHtml(key, lang) {
  if (!NOTICE_KEYS.includes(String(key || ''))) return '';
  return `<div class="notice" role="status">${esc(t(lang, `notice_${key}`))}</div>`;
}

/* --------------------------------------------------------------------------
 * 样式：消息列表占据留言框以外的全部宽度。
 * 主题变量写在 :root / html[data-board-theme=...]，不再用 data-theme，
 * 避免和主题按钮的 [data-theme] 选择器互相打架。
 * ------------------------------------------------------------------------ */
function css() {
  return `
:root {
  color-scheme: light;
  --bg:#f6f7f6; --surface:#fff; --surface2:#fbfbfa; --line:#dfe3e0; --line2:#e2e3df;
  --text:#17202a; --muted:#667085; --accent:#0b6b61; --accent-strong:#09574e; --accent-soft:#e9f6f3;
  --gold:#945f00; --featured:#fffdf7; --danger:#8f2f2f; --danger-soft:#f5dfdf;
  --pill:#eceff1; --input-bg:#fff; --input-line:#c9cbc5; --shadow:0 1px 2px rgba(0,0,0,.035);
}
html[data-board-theme="light"] {
  color-scheme: light;
  --bg:#f6f7f6; --surface:#fff; --surface2:#fbfbfa; --line:#dfe3e0; --line2:#e2e3df;
  --text:#17202a; --muted:#667085; --accent:#0b6b61; --accent-strong:#09574e; --accent-soft:#e9f6f3;
  --gold:#945f00; --featured:#fffdf7; --danger:#8f2f2f; --danger-soft:#f5dfdf;
  --pill:#eceff1; --input-bg:#fff; --input-line:#c9cbc5; --shadow:0 1px 2px rgba(0,0,0,.035);
}
html[data-board-theme="dark"] {
  color-scheme: dark;
  --bg:#0c1117; --surface:#121a23; --surface2:#0f161d; --line:#273444; --line2:#303e50;
  --text:#e6edf3; --muted:#99a5b3; --accent:#55c9c0; --accent-strong:#71d6ce; --accent-soft:#102c30;
  --gold:#d79a4e; --featured:#191811; --danger:#ef8a8a; --danger-soft:#3b2325;
  --pill:#1c2632; --input-bg:#0b1117; --input-line:#344358; --shadow:0 1px 2px rgba(0,0,0,.35);
}
@media (prefers-color-scheme: dark) {
  html:not([data-board-theme="light"]) {
    color-scheme: dark;
    --bg:#0c1117; --surface:#121a23; --surface2:#0f161d; --line:#273444; --line2:#303e50;
    --text:#e6edf3; --muted:#99a5b3; --accent:#55c9c0; --accent-strong:#71d6ce; --accent-soft:#102c30;
    --gold:#d79a4e; --featured:#191811; --danger:#ef8a8a; --danger-soft:#3b2325;
    --pill:#1c2632; --input-bg:#0b1117; --input-line:#344358; --shadow:0 1px 2px rgba(0,0,0,.35);
  }
}
* { box-sizing: border-box; }
html { font-size: 15px; }
body { margin:0; background:var(--bg); color:var(--text); font:15px/1.55 system-ui,-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif; }
a { color:var(--accent); text-decoration:none; }
a:hover { text-decoration:underline; }
h1 { margin:0; font-size:1.35rem; line-height:1.25; font-weight:780; letter-spacing:0; }
h2 { margin:18px 0 8px; font-size:1rem; line-height:1.25; font-weight:720; }
h3 { margin:0; font-size:.98rem; font-weight:720; }
.topbar { position:sticky; top:0; z-index:20; display:flex; justify-content:space-between; align-items:center; gap:10px 14px; padding:8px 14px; background:var(--surface); border-bottom:1px solid var(--line); box-shadow:var(--shadow); flex-wrap:wrap; }
.topbar-left { display:flex; align-items:center; gap:12px; min-width:0; flex-wrap:wrap; }
.brand { color:var(--text); font-weight:800; font-size:1rem; line-height:1.15; white-space:nowrap; }
.brand-sub { color:var(--muted); font-weight:600; font-size:.78rem; }
.boards { display:flex; align-items:center; gap:4px; flex-wrap:wrap; }
.board { display:inline-flex; align-items:center; gap:6px; padding:5px 10px; border-radius:999px; color:var(--text); font-weight:700; font-size:.86rem; background:transparent; border:1px solid transparent; }
.board:hover { background:var(--pill); text-decoration:none; }
.board.active { background:var(--accent-soft); border-color:var(--accent); }
.board-logo { font-size:1rem; line-height:1; }
.board-name { white-space:nowrap; }
.controls { display:flex; align-items:center; gap:8px; flex-wrap:wrap; }
.ext-links { display:inline-flex; align-items:center; gap:6px; flex-wrap:wrap; }
.ext { display:inline-flex; align-items:baseline; padding:5px 10px; border:1px solid var(--line); border-radius:999px; background:var(--surface2); color:var(--text); font-size:.8rem; font-weight:700; white-space:nowrap; }
.ext:hover { border-color:var(--accent); color:var(--accent); text-decoration:none; }
.ext-tag { font-size:.74rem; font-weight:600; color:var(--muted); }
.ext-tag::before { content:" · "; color:var(--line2); }
.ext:hover .ext-tag { color:var(--accent); }
.segment { display:inline-flex; border:1px solid var(--line); background:var(--pill); border-radius:999px; overflow:hidden; }
.segment button { min-width:36px; border:0; background:transparent; color:var(--muted); font:inherit; font-size:12px; padding:5px 8px; cursor:pointer; }
.segment button.active { background:var(--accent); color:var(--surface); font-weight:700; }
main { width:100%; max-width:2200px; margin:0 auto; padding:14px 14px 72px; }
main.narrow { max-width:560px; }
.layout { display:grid; grid-template-columns:minmax(0,1fr); gap:14px; }
@media (min-width:1000px) {
  .layout { grid-template-columns:minmax(0,1fr) clamp(320px, 26vw, 480px); align-items:start; }
  .aside-sticky { position:sticky; top:76px; max-height:calc(100vh - 96px); overflow:auto; }
}
.card { background:var(--surface); border:1px solid var(--line); border-radius:8px; padding:12px; box-shadow:var(--shadow); margin:10px 0; }
.card.compact { padding:10px; }
.featured { border-left:3px solid var(--gold); background:var(--featured); }
.answer { margin-top:10px; padding-top:9px; border-top:1px dashed var(--line2); color:var(--accent); }
.meta { color:var(--muted); font-size:.78rem; line-height:1.45; }
.small { font-size:.8rem; color:var(--muted); }
.notice { padding:9px 11px; background:var(--accent-soft); border:1px solid var(--accent); border-radius:7px; margin:10px 0; font-size:.9rem; }
.notice.error { background:var(--danger-soft); border-color:var(--danger); color:var(--danger); }
.pills { display:flex; flex-wrap:wrap; gap:7px; margin:8px 0 12px; align-items:center; }
.pill { display:inline-block; padding:4px 8px; border-radius:999px; background:var(--pill); color:var(--muted); font-size:.76rem; }
a.pill { color:var(--muted); }
.pill.pending { background:#fff0cc; color:#7a5b00; }
.pill.approved { background:#dff5e6; color:#20613a; }
.pill.rejected, .pill.deleted { background:var(--danger-soft); color:var(--danger); }
.pill.active { outline:2px solid var(--accent); color:var(--text); font-weight:700; }
.pill .count { color:var(--muted); }
.pills-sep { width:1px; align-self:stretch; background:var(--line); margin:0 3px; }
@media (prefers-color-scheme: dark) {
  html:not([data-board-theme="light"]) .pill.pending { background:#3a2f12; color:#f0bf63; }
  html:not([data-board-theme="light"]) .pill.approved { background:#153321; color:#7ad79c; }
}
button, .btn { font:inherit; min-height:31px; padding:6px 10px; border:1px solid var(--accent); background:var(--accent); color:var(--surface); border-radius:6px; cursor:pointer; display:inline-flex; align-items:center; justify-content:center; }
button:hover, .btn:hover { filter:brightness(.97); }
button.secondary, .btn.secondary { background:var(--surface); color:var(--text); border-color:var(--line); }
button.danger { background:var(--surface); color:var(--danger); border-color:var(--danger); }
.actions { display:flex; flex-wrap:wrap; gap:6px; margin-top:10px; }
.actions form { margin:0; }
form { margin:0; }
.form { display:grid; grid-template-columns:minmax(0,1fr); gap:9px; }
.row2 { display:grid; grid-template-columns:minmax(0,1fr) minmax(0,1fr); gap:9px; }
.contact-group { display:grid; grid-template-columns:minmax(0,1fr); gap:8px; padding:8px 0 2px; }
.contact-grid { display:grid; grid-template-columns:repeat(auto-fit, minmax(min(150px,100%), 1fr)); gap:8px; }
.contact-grid > div { min-width:0; }
.contact-group .label-line { color:var(--muted); font-size:.78rem; font-weight:700; }
.trace { color:var(--muted); font-size:.78rem; line-height:1.45; overflow-wrap:anywhere; }
.trace code { font-family:ui-monospace,SFMono-Regular,Menlo,monospace; font-size:.76rem; }
@media (max-width:760px) { .row2 { grid-template-columns:1fr; } .contact-grid { grid-template-columns:minmax(0,1fr) minmax(0,1fr); } .ext-tag { display:none; } }
label { display:block; color:var(--muted); font-size:.78rem; font-weight:700; margin-bottom:3px; }
input[type="text"], input[type="password"], textarea, select { width:100%; min-width:0; min-height:31px; padding:7px 9px; border:1px solid var(--input-line); border-radius:6px; background:var(--input-bg); color:var(--text); font:inherit; font-size:.95rem; }
textarea { min-height:122px; resize:vertical; }
input:focus, textarea:focus, select:focus { outline:2px solid var(--accent); outline-offset:1px; }
input.hp, .hp { position:absolute; left:-9999px; opacity:0; width:1px; min-width:0; max-width:1px; height:1px; overflow:hidden; }
.searchbar { display:flex; gap:7px; margin:10px 0 14px; }
.searchbar input { flex:1; }
.admin-top { display:flex; justify-content:space-between; align-items:center; gap:10px; flex-wrap:wrap; margin-bottom:8px; }
.admin-grid { display:grid; grid-template-columns:repeat(auto-fit, minmax(min(220px,100%),1fr)); gap:9px; margin-top:10px; }
.admin-grid > div { min-width:0; }
.checkbox { color:var(--muted); font-size:.84rem; display:inline-flex; align-items:center; gap:5px; font-weight:600; }
.checkbox input { width:auto; min-height:auto; padding:0; margin:0; }
.upload-status { min-height:18px; font-size:.8rem; color:var(--muted); }
.upload-status.ok { color:var(--accent); }
.upload-status.error { color:var(--danger); }
img { max-width:100%; height:auto; border-radius:6px; }
.content { min-width:0; }
.content article { min-width:0; }
  `;
}

/* --------------------------------------------------------------------------
 * 客户端脚本：只负责主题（localStorage）和语言（cookie + 重新加载）。
 * 语言采用「服务端按 cookie 渲染 + 重新加载」，所以整页文案都会切换。
 * ------------------------------------------------------------------------ */
const CLIENT_JS = `
var THEME_KEY = 'board-theme';
var LANG_COOKIE = ${JSON.stringify(config.langCookieName)};
var state = { theme: 'auto' };
function readStored(key, fallback) {
  try {
    return localStorage.getItem(key) || fallback;
  } catch (e) {
    return fallback;
  }
}
function writeStored(key, value) {
  try {
    localStorage.setItem(key, value);
  } catch (e) {
    // ignore
  }
}
function applyTheme() {
  document.documentElement.dataset.boardTheme = state.theme;
  for (const btn of document.querySelectorAll('button[data-theme]')) {
    var active = btn.dataset.theme === state.theme;
    btn.classList.toggle('active', active);
    btn.setAttribute('aria-pressed', active ? 'true' : 'false');
  }
}
function markLangButtons() {
  var current = document.documentElement.dataset.boardLang || 'zh';
  for (const btn of document.querySelectorAll('button[data-lang]')) {
    var active = btn.dataset.lang === current;
    btn.classList.toggle('active', active);
    btn.setAttribute('aria-pressed', active ? 'true' : 'false');
  }
}
function setTheme(theme) {
  state.theme = theme;
  writeStored(THEME_KEY, theme);
  applyTheme();
}
function setLang(lang) {
  var current = document.documentElement.dataset.boardLang || 'zh';
  if (lang === current) return;
  try {
    localStorage.setItem('board-lang', lang);
  } catch (e) {
    // ignore
  }
  var maxAge = 365 * 24 * 60 * 60;
  document.cookie = LANG_COOKIE + '=' + lang + ';path=/;max-age=' + maxAge + ';samesite=lax';
  var url = new URL(window.location.href);
  url.searchParams.set('lang', lang);
  url.searchParams.delete('notice');
  window.location.assign(url.toString());
}
// 主题按钮和语言按钮各自直接绑定，不做 document 级事件委托：
// 委托会被 html 上的属性选择器误伤（原来英文切换失效就是这个原因）。
function bindControlButtons() {
  for (const btn of document.querySelectorAll('button[data-theme]')) {
    btn.addEventListener('click', function () { setTheme(btn.dataset.theme || 'auto'); });
  }
  for (const btn of document.querySelectorAll('button[data-lang]')) {
    btn.addEventListener('click', function () { setLang(btn.dataset.lang || 'zh'); });
  }
  for (const btn of document.querySelectorAll('[data-confirm-key]')) {
    btn.addEventListener('click', function (event) {
      var text = btn.getAttribute('data-confirm-text') || 'OK?';
      if (!window.confirm(text)) event.preventDefault();
    });
  }
}
function currentImageCount(textarea) {
  var value = String(textarea.value || '');
  var count = 0;
  var index = 0;
  while (index < value.length) {
    var start = value.indexOf('![', index);
    if (start < 0) break;
    var close = value.indexOf('](/uploads/', start + 2);
    if (close < 0) {
      index = start + 2;
      continue;
    }
    count += 1;
    index = close + 10;
  }
  return count;
}
function showStatus(form, key, isError) {
  var box = form && form.querySelector ? form.querySelector('.upload-status') : null;
  if (!box) return;
  var text = (CLIENT_TEXT[key] || {})[document.documentElement.dataset.boardLang || 'zh'] || CLIENT_TEXT[key].zh || '';
  box.textContent = text;
  box.classList.toggle('error', Boolean(isError));
  box.classList.toggle('ok', !isError);
  clearTimeout(box.timer);
  box.timer = setTimeout(function () {
    box.textContent = '';
    box.classList.remove('error', 'ok');
  }, 5000);
}
function insertImageMarkdown(textarea, form, id) {
  if (currentImageCount(textarea) >= ${config.maxImagesPerMessage}) {
    showStatus(form, 'too_many', true);
    return;
  }
  var start = typeof textarea.selectionStart === 'number' ? textarea.selectionStart : textarea.value.length;
  var end = typeof textarea.selectionEnd === 'number' ? textarea.selectionEnd : start;
  var newline = String.fromCharCode(10);
  var prefix = start > 0 && textarea.value.slice(start - 1, start) !== newline ? newline : '';
  var md = prefix + '![贴图](/uploads/' + id + ')';
  if (textarea.setRangeText) {
    textarea.setRangeText(md, start, end, 'end');
  } else {
    textarea.value = textarea.value.slice(0, start) + md + textarea.value.slice(end);
  }
  textarea.dispatchEvent(new Event('input', { bubbles: true }));
}
function readAsDataURL(file) {
  return new Promise(function (resolve, reject) {
    var reader = new FileReader();
    reader.onload = function () { resolve(reader.result); };
    reader.onerror = function () { reject(new Error('upload_failed')); };
    reader.readAsDataURL(file);
  });
}
async function uploadImage(file, textarea, form) {
  if (!file || !String(file.type || '').startsWith('image/')) {
    showStatus(form, 'not_image', true);
    return;
  }
  if (file.size > MAX_UPLOAD_BYTES) {
    showStatus(form, 'too_large', true);
    return;
  }
  if (currentImageCount(textarea) >= ${config.maxImagesPerMessage}) {
    showStatus(form, 'too_many', true);
    return;
  }
  var csrf = form.querySelector('input[name="csrf"]');
  if (!csrf) return;
  showStatus(form, 'uploading', false);
  try {
    var data = await readAsDataURL(file);
    var response = await fetch('/uploads.json', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ csrf: csrf.value, data: data, name: file.name || '' })
    });
    var json = await response.json().catch(function () { return {}; });
    if (!response.ok || !json.ok) {
      throw new Error(CLIENT_KEYS.indexOf(json.error) >= 0 ? json.error : 'upload_failed');
    }
    insertImageMarkdown(textarea, form, json.id);
    showStatus(form, 'uploaded', false);
  } catch (error) {
    showStatus(form, error.message || 'upload_failed', true);
  }
}
function clipboardImageFiles(clipboardData) {
  if (!clipboardData) return [];
  var fromItems = Array.from(clipboardData.items || [])
    .filter(function (item) { return item.kind === 'file' || String(item.type || '').startsWith('image/'); })
    .map(function (item) { return item.getAsFile(); })
    .filter(Boolean);
  if (fromItems.length) return fromItems;
  return Array.from(clipboardData.files || []).filter(function (file) { return String(file.type || '').startsWith('image/'); });
}
function bindUploads() {
  document.addEventListener('paste', function (event) {
    var textarea = event.target;
    if (!textarea || textarea.tagName !== 'TEXTAREA' || !textarea.form || !textarea.form.hasAttribute('data-image-upload')) return;
    var files = clipboardImageFiles(event.clipboardData);
    if (!files.length) return;
    event.preventDefault();
    files.forEach(function (file) { uploadImage(file, textarea, textarea.form); });
  });
  document.addEventListener('dragover', function (event) {
    var form = event.target && event.target.closest ? event.target.closest('form[data-image-upload]') : null;
    if (!form) return;
    var files = Array.from((event.dataTransfer && event.dataTransfer.files) || []);
    if (files.some(function (file) { return String(file.type || '').startsWith('image/'); })) event.preventDefault();
  });
  document.addEventListener('drop', function (event) {
    var form = event.target && event.target.closest ? event.target.closest('form[data-image-upload]') : null;
    if (!form) return;
    var files = Array.from((event.dataTransfer && event.dataTransfer.files) || []).filter(function (file) {
      return String(file.type || '').startsWith('image/');
    });
    if (!files.length) return;
    event.preventDefault();
    var textarea = form.querySelector('textarea');
    if (textarea) files.forEach(function (file) { uploadImage(file, textarea, form); });
  });
}
function randomToken() {
  var c = self.crypto || window.crypto;
  if (c && c.randomUUID) return c.randomUUID();
  var bytes = new Uint8Array(16);
  if (c && c.getRandomValues) c.getRandomValues(bytes);
  else {
    for (var i = 0; i < bytes.length; i++) bytes[i] = Math.floor(Math.random() * 256);
  }
  return Array.from(bytes, function (b) { return b.toString(16).padStart(2, '0'); }).join('');
}
function submitterToken() {
  var key = 'board-submitter-id';
  var value = readStored(key, '');
  if (!/^[A-Za-z0-9_-]{8,128}$/.test(value)) {
    value = randomToken();
    writeStored(key, value);
  }
  return value;
}
function bindSubmitterToken() {
  var value = submitterToken();
  for (const el of document.querySelectorAll('input[name="submitter_token"]')) {
    el.value = value;
  }
}
function trimSlash(p) {
  var value = String(p || '/');
  while (value.length > 1 && value.charAt(value.length - 1) === '/') value = value.slice(0, -1);
  return value || '/';
}
function syncBoardHash() {
  // 地址栏 #<slug>（如 #agentsvc）用于直接切到对应频道；这里只做跳转，不做别的。
  var hash = String(window.location.hash || '');
  if (hash.charAt(0) === '#') hash = hash.slice(1);
  if (hash.charAt(0) === '/') hash = hash.slice(1);
  if (!hash) return;
  var target = BOARD_HASHES[hash];
  if (!target) return;
  if (trimSlash(window.location.pathname) === trimSlash(target)) return;
  window.location.replace(target + '#/' + hash);
}
state.theme = readStored(THEME_KEY, 'auto');
applyTheme();
markLangButtons();
bindControlButtons();
bindUploads();
bindSubmitterToken();
syncBoardHash();
// 已经打开的页面里在地址栏输入 #agentsvc 也要能切频道，所以监听 hashchange。
window.addEventListener('hashchange', function () { syncBoardHash(); });
`;

function boardHashMap() {
  const map = {};
  for (const channel of CHANNELS) {
    map[channel.id] = channelPath(channel.id);
    map[channel.slug] = channelPath(channel.id);
  }
  return map;
}

// 地址栏带 #<slug> 时（如 https://…/#agentsvc）在渲染前就切到对应频道，避免先闪一下默认频道。
function boardHashRedirectScript() {
  return `<script>
(function () {
  var boards = ${JSON.stringify(boardHashMap())};
  var hash = String(window.location.hash || '').replace(/^#\\/?/, '');
  if (!hash || !boards[hash]) return;
  var target = boards[hash];
  var current = String(window.location.pathname || '').replace(/\\/+$/, '') || '/';
  var want = target.replace(/\\/+$/, '') || '/';
  if (current === want) return;
  window.location.replace(target + '#/' + hash);
})();
</script>`;
}

function clientScript(lang) {
  const text = {};
  for (const key of CLIENT_KEYS) {
    text[key] = { zh: zh[key] || '', en: en[key] || '' };
  }
  return `<script>
const MAX_UPLOAD_BYTES = ${Number(config.maxImageBytes)};
const CLIENT_KEYS = ${JSON.stringify(CLIENT_KEYS)};
const CLIENT_TEXT = ${JSON.stringify(text)};
const BOARD_HASHES = ${JSON.stringify(boardHashMap())};
${CLIENT_JS}
</script>`;
}

function pageControls(lang) {
  return `
${brandLinksHtml(lang)}
<div class="segment" role="group" aria-label="${attr(t(lang, 'theme'))}">
  <button type="button" data-theme="auto">${esc(t(lang, 'theme_auto'))}</button>
  <button type="button" data-theme="light">${esc(t(lang, 'theme_light'))}</button>
  <button type="button" data-theme="dark">${esc(t(lang, 'theme_dark'))}</button>
</div>
<div class="segment" role="group" aria-label="${attr(t(lang, 'language'))}">
  <button type="button" data-lang="zh"${lang === 'zh' ? ' class="active" aria-pressed="true"' : ' aria-pressed="false"'} lang="zh">中文</button>
  <button type="button" data-lang="en"${lang === 'en' ? ' class="active" aria-pressed="true"' : ' aria-pressed="false"'} lang="en">EN</button>
</div>
`;
}

function topbar(session, lang, channelId, options = {}) {
  const channel = channelOf(channelId);
  const adminLink = options.adminLink === false
    ? ''
    : `<a class="btn secondary" href="/admin">${esc(options.adminOnAdmin ? t(lang, 'public_page') : t(lang, 'admin'))}</a>`;
  const logoutForm = options.adminOnAdmin
    ? `<form method="post" action="/admin/logout">${csrfInput(session)}<button type="submit" class="secondary">${esc(t(lang, 'logout'))}</button></form>`
    : '';
  return `
<header class="topbar">
  <div class="topbar-left">
    <a class="brand" href="/" title="${attr(siteTitle(lang))}">${esc(siteTitle(lang))}</a>
    ${boardNav(channel.id, lang)}
  </div>
  <div class="controls">
    ${pageControls(lang)}
    ${adminLink}
    ${logoutForm}
  </div>
</header>`;
}

function layout(title, content, lang, options = {}) {
  const head = options.head || '';
  return `<!doctype html>
<html lang="${lang === 'en' ? 'en' : 'zh-CN'}" data-board-theme="auto" data-board-lang="${lang}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="robots" content="index,follow">
<title>${esc(title)}</title>
${boardHashRedirectScript()}
<style>
${css()}
</style>
${head}
</head>
<body>
${content}
${clientScript(lang)}
</body>
</html>
`;
}

function csrfInput(session) {
  return `<input type="hidden" name="csrf" value="${attr(session.csrf)}">`;
}

function submitterTokenInput() {
  return `<input type="hidden" name="submitter_token" value="">`;
}

function contactFieldLabel(field, lang) {
  return t(lang, `contact_${field.name}`) || field.name;
}

function publicContactFields(lang) {
  return CONTACT_FIELDS.map(
    (field) => `<div>
  <label for="${field.input}">${esc(contactFieldLabel(field, lang))}</label>
  <input id="${field.input}" name="${field.input}" maxlength="${field.max}" autocomplete="off" inputmode="${field.name === 'phone' || field.name === 'qq' ? 'tel' : field.name === 'email' ? 'email' : 'text'}" placeholder="${esc(contactFieldLabel(field, lang))}">
</div>`
  ).join('');
}

function adminContactFields(message, lang) {
  return CONTACT_FIELDS.map(
    (field) => `<div>
  <label for="admin_${field.input}">${esc(contactFieldLabel(field, lang))}</label>
  <input id="admin_${field.input}" name="${field.input}" maxlength="${field.max}" value="${attr(message.contacts?.[field.name] || '')}" autocomplete="off" inputmode="${field.name === 'phone' || field.name === 'qq' ? 'tel' : field.name === 'email' ? 'email' : 'text'}" placeholder="${esc(contactFieldLabel(field, lang))}">
</div>`
  ).join('');
}

function shortUserAgent(value) {
  const ua = cleanUserAgent(value);
  return ua.length > 180 ? `${ua.slice(0, 177)}...` : ua;
}

function traceLine(message, lang) {
  const submitter = message.submitterId || '—';
  const ip = message.clientIp || '—';
  const ua = shortUserAgent(message.userAgent) || '—';
  const fullUa = cleanUserAgent(message.userAgent);
  return `<div class="trace">
  <span>${esc(t(lang, 'submitted_from'))}</span>
  <span>${esc(t(lang, 'identity'))}</span> <code>${esc(submitter)}</code>
  · <span>${esc(t(lang, 'ip'))}</span> <code>${esc(ip)}</code>
  · <span>${esc(t(lang, 'ua'))}</span> <code title="${attr(fullUa)}">${esc(ua)}</code>
</div>`;
}

function publicPage(session, lang, channelId, flash) {
  const channel = channelOf(channelId);
  const approved = state.messages
    .filter((m) => m.channel === channel.id && m.status === 'approved')
    .sort((a, b) => Number(b.id) - Number(a.id));
  const featured = approved.filter((m) => m.featured && m.answerVisible);
  const rest = approved.filter((m) => !(m.featured && m.answerVisible));

  const featuredHtml = featured.length
    ? `<h2>${esc(t(lang, 'featured'))}</h2>${featured.map((m) => publicCard(m, lang)).join('')}`
    : '';
  const listHtml = rest.length
    ? rest.map((m) => publicCard(m, lang)).join('')
    : `<div class="card">${esc(t(lang, 'no_public'))}</div>`;

  const title = `${channelName(channel, lang)} · ${siteTitle(lang)}`;
  const content = `
${topbar(session, lang, channel.id, {})}
<main>
  ${noticeHtml(flash, lang)}
  <div class="layout">
    <section class="content">
      <h1>${channel.logo} ${esc(channelName(channel, lang))}</h1>
      ${featuredHtml}
      <h2>${esc(t(lang, 'all_messages'))}</h2>
      ${listHtml}
    </section>
    <aside class="card aside-sticky form-card">
      <h2>${esc(t(lang, 'leave'))}</h2>
      <form class="form" method="post" action="${attr(messageAction(channel.id))}" data-image-upload>
        ${csrfInput(session)}
        ${submitterTokenInput()}
        <input type="hidden" name="board" value="${attr(channel.id)}">
        <input class="hp" type="text" name="website" tabindex="-1" autocomplete="off" aria-hidden="true">
        <div class="row2">
          <div>
            <label for="name">${esc(t(lang, 'name'))}</label>
            <input id="name" name="name" maxlength="80" autocomplete="name">
          </div>
        </div>
        <div class="contact-group">
          <div class="label-line">${esc(t(lang, 'contact'))}</div>
          <div class="contact-grid">${publicContactFields(lang)}</div>
          <div class="small">${esc(t(lang, 'contact_note'))}</div>
        </div>
        <div>
          <label for="question">${esc(t(lang, 'question'))}</label>
          <textarea id="question" name="question" maxlength="4000" required></textarea>
        </div>
        <div class="small">${esc(t(lang, 'paste_hint'))}</div>
        <div class="upload-status" aria-live="polite"></div>
        <div><button type="submit">${esc(t(lang, 'submit'))}</button></div>
        <div class="small">${esc(t(lang, 'review_note'))}</div>
      </form>
    </aside>
  </div>
</main>
`;
  return layout(title, content, lang);
}

function publicCard(message, lang) {
  const who = message.name || t(lang, 'anonymous');
  const answer =
    message.answerVisible && message.answer
      ? `<div class="answer"><strong>${esc(t(lang, 'answer_label'))}</strong><br>${renderRich(message.answer, message.attachments)}</div>`
      : '';
  return `<article class="card${message.featured && message.answerVisible ? ' featured' : ''}">
<div class="admin-top"><h3>${esc(who)}</h3><div class="meta">${esc(formatTime(message.createdAt, lang))}</div></div>
<div>${renderRich(message.question, message.attachments)}</div>
${answer}
</article>`;
}

function loginPage(lang, flash, session) {
  const content = `
${topbar(session, lang, DEFAULT_CHANNEL, { adminLink: false })}
<main class="narrow">
  ${noticeHtml(flash, lang)}
  <section class="card">
    <h2>${esc(t(lang, 'admin_login'))}</h2>
    <form class="form" method="post" action="/admin/login">
      ${csrfInput(session)}
      <div><label for="username">${esc(t(lang, 'username'))}</label><input id="username" name="username" autocomplete="username" required></div>
      <div><label for="password">${esc(t(lang, 'password'))}</label><input id="password" type="password" name="password" autocomplete="current-password" required></div>
      <div><button type="submit">${esc(t(lang, 'login'))}</button></div>
    </form>
  </section>
</main>
`;
  return layout(t(lang, 'admin_login'), content, lang);
}

function adminPage(session, lang, statusFilter, query, flash, boardFilter) {
  const counts = {
    all: state.messages.length,
    pending: state.messages.filter((m) => m.status === 'pending').length,
    approved: state.messages.filter((m) => m.status === 'approved').length,
    rejected: state.messages.filter((m) => m.status === 'rejected').length,
    deleted: state.messages.filter((m) => m.status === 'deleted').length,
    featured: state.messages.filter((m) => m.status === 'approved' && m.featured && m.answerVisible).length,
  };
  const messages = filterAdminMessages(statusFilter, query, boardFilter);

  const tabs = ['all', 'pending', 'approved', 'rejected', 'deleted', 'featured']
    .map((key) => {
      const active = key === statusFilter ? ' active' : '';
      const href = adminListHref({ status: key, q: query, board: boardFilter });
      const label = key === 'featured' ? t(lang, 'featured_tab') : t(lang, `status_${key}`);
      return `<a class="pill${active}" href="${attr(href)}"><span>${esc(label)}</span> <span class="count">${counts[key]}</span></a>`;
    })
    .join('');

  const boardTabs = [`<a class="pill${boardFilter === 'all' ? ' active' : ''}" href="${attr(adminListHref({ status: statusFilter, q: query, board: 'all' }))}">${esc(t(lang, 'all_boards'))} <span class="count">${state.messages.length}</span></a>`]
    .concat(
      CHANNELS.map((channel) => {
        const total = state.messages.filter((m) => m.channel === channel.id).length;
        const href = adminListHref({ status: statusFilter, q: query, board: channel.id });
        return `<a class="pill${boardFilter === channel.id ? ' active' : ''}" href="${attr(href)}"><span>${channel.logo}</span> ${esc(channelName(channel, lang))} <span class="count">${total}</span></a>`;
      })
    )
    .join('');

  const content = `
${topbar(session, lang, channelOf(boardFilter === 'all' ? DEFAULT_CHANNEL : boardFilter).id, { adminOnAdmin: true })}
<main>
  ${noticeHtml(flash, lang)}
  <div class="pills">${boardTabs}</div>
  <div class="pills">${tabs}</div>
  <form class="searchbar" method="get" action="/admin">
    <input type="hidden" name="status" value="${attr(statusFilter)}">
    <input type="hidden" name="board" value="${attr(boardFilter)}">
    <input type="text" name="q" value="${attr(query)}" placeholder="${attr(t(lang, 'title_placeholder'))}">
    <button type="submit">${esc(t(lang, 'search'))}</button>
  </form>
  ${messages.length ? messages.map((m) => adminCard(m, session, lang, statusFilter, query, boardFilter)).join('') : `<div class="card">${esc(t(lang, 'no_messages'))}</div>`}
</main>
`;
  return layout(`${siteTitle(lang)} · ${t(lang, 'admin_title')}`, content, lang);
}

function adminListHref({ status, q, board }) {
  const params = new URLSearchParams();
  params.set('status', status || 'all');
  if (board && board !== 'all') params.set('board', board);
  if (q) params.set('q', q);
  return `/admin?${params.toString()}`;
}

function filterAdminMessages(statusFilter, query, boardFilter) {
  const q = String(query || '').trim().toLowerCase();
  let messages = [...state.messages];
  if (boardFilter && boardFilter !== 'all') {
    messages = messages.filter((m) => m.channel === boardFilter);
  }
  if (statusFilter === 'featured') {
    messages = messages.filter((m) => m.status === 'approved' && m.featured && m.answerVisible);
  } else if (statusFilter !== 'all') {
    messages = messages.filter((m) => m.status === statusFilter);
  }
  if (q) {
    messages = messages.filter((m) => {
      return [
        m.id,
        m.channel,
        m.name,
        contactSearchText(m.contacts),
        m.contactHash,
        m.clientIp,
        m.userAgent,
        m.submitterId,
        m.question,
        m.answer,
      ]
        .join(' ')
        .toLowerCase()
        .includes(q);
    });
  }
  return messages.sort((a, b) => {
    if (statusFilter === 'all' || statusFilter === 'featured') {
      return Number(b.id) - Number(a.id);
    }
    if (statusFilter === 'pending') return Number(b.id) - Number(a.id);
    return Number(b.updatedAt > a.updatedAt ? 1 : -1);
  });
}

function adminCard(message, session, lang, filterStatus = 'all', query = '', boardFilter = 'all') {
  const channel = channelOf(message.channel);
  return `<article class="card compact">
<div class="admin-top">
  <h3>#${message.id} <span class="pill ${message.status}">${esc(statusLabel(message.status, lang))}</span> <span class="pill">${channel.logo} ${esc(channelName(channel, lang))}</span></h3>
  <div class="meta">${esc(t(lang, 'submitted'))}${esc(formatTime(message.createdAt, lang))} · ${esc(t(lang, 'updated'))}${esc(formatTime(message.updatedAt, lang))}</div>
</div>
<form class="form" method="post" action="${attr(adminMessageAction(message.channel, message.id))}" data-image-upload>
${csrfInput(session)}
<input type="hidden" name="filter_status" value="${attr(filterStatus)}">
<input type="hidden" name="filter_q" value="${attr(query)}">
<input type="hidden" name="filter_board" value="${attr(boardFilter)}">
<div class="admin-grid">
  <div><label>${esc(t(lang, 'name_field'))}</label><input name="name" maxlength="80" value="${attr(message.name)}"></div>
</div>
<div class="contact-group">
  <div class="label-line">${esc(t(lang, 'contact'))}</div>
  <div class="contact-grid">${adminContactFields(message, lang)}</div>
  ${traceLine(message, lang)}
</div>
<div><label>${esc(t(lang, 'question_field'))}</label><textarea name="question" maxlength="4000">${esc(message.question)}</textarea></div>
<div class="upload-status" aria-live="polite"></div>
<div><label>${esc(t(lang, 'answer_field'))}</label><textarea name="answer" maxlength="4000">${esc(message.answer)}</textarea></div>
<div class="actions" style="margin-top:0">
<label class="checkbox"><input type="checkbox" name="answer_visible" value="1"${message.answerVisible ? ' checked' : ''}> ${esc(t(lang, 'answer_visible'))}</label>
<label class="checkbox"><input type="checkbox" name="featured" value="1"${message.featured ? ' checked' : ''}> ${esc(t(lang, 'featured_checkbox'))}</label>
</div>
<div class="actions">
<button type="submit" name="action" value="save" class="secondary">${esc(t(lang, 'save'))}</button>
<button type="submit" name="action" value="approve">${esc(t(lang, 'show'))}</button>
<button type="submit" name="action" value="reject" class="secondary">${esc(t(lang, 'hide'))}</button>
<button type="submit" name="action" value="restore" class="secondary">${esc(t(lang, 'restore'))}</button>
<button type="submit" name="action" value="delete" class="danger" data-confirm-key="delete_confirm" data-confirm-text="${attr(t(lang, 'delete_confirm'))}">${esc(t(lang, 'delete'))}</button>
${message.status === 'deleted' ? `<button type="submit" name="action" value="purge" class="danger" data-confirm-key="purge_confirm" data-confirm-text="${attr(t(lang, 'purge_confirm'))}">${esc(t(lang, 'purge'))}</button>` : ''}
</div>
</form>
</article>`;
}

// 频道内提交的 action 就是频道路径；管理动作走 <频道路径>/messages/<id>。
function messageAction(channelId) {
  return channelPath(channelId);
}

function adminMessageAction(channelId, id) {
  const base = channelPath(channelId).replace(/\/$/, '');
  return `${base}/messages/${id}`;
}

function simplePage(lang, title, heading, note, homeHref) {
  return layout(title, `<main class="narrow"><div class="card"><h1>${esc(heading)}</h1><div>${esc(note)}</div><p><a href="${attr(homeHref)}">${esc(t(lang, 'back_home'))}</a></p></div></main>`, lang);
}

function notFound(res, lang, msg) {
  sendHtml(res, 404, simplePage(lang, t(lang, 'not_found_title'), t(lang, 'not_found_title'), msg || t(lang, 'not_found'), '/'));
}

function badRequest(res, lang, msg) {
  sendHtml(res, 400, simplePage(lang, t(lang, 'bad_request_title'), t(lang, 'bad_request_title'), msg || t(lang, 'bad_request_title'), '/'));
}

function checkRate(key, limit = 5) {
  const now = Date.now();
  const items = (rateLimit.get(key) || []).filter((t) => now - t < 60 * 60 * 1000);
  if (items.length >= limit) {
    rateLimit.set(key, items);
    return false;
  }
  items.push(now);
  rateLimit.set(key, items);
  return true;
}

function withLang(href, lang) {
  const sep = href.includes('?') ? '&' : '?';
  return `${href}${sep}lang=${lang}`;
}

async function handlePublicPost(req, res, body, lang, channelId) {
  const channel = channelOf(channelId);
  const boardPath = channelPath(channel.id);
  if (!safeEqual(single(body.csrf), req.session.csrf)) {
    badRequest(res, lang, 'CSRF 校验失败');
    return;
  }

  if (single(body.website)) {
    redirect(res, withLang(boardPath, lang));
    return;
  }

  const submitterId = hashSubmitterToken(body.submitter_token);
  const ip = clientIp(req);
  if (!checkRate(`submit:${ip}`, 8) || !checkRate(`identity:${submitterId || ip}`, 5)) {
    badRequest(res, lang, '提交太频繁，请稍后再试');
    return;
  }

  const contactResult = readContactFields(body);
  if (!contactResult.ok) {
    redirect(res, withLang(`${boardPath}?notice=invalid_contact`, lang));
    return;
  }

  const contacts = contactResult.contacts;
  const contactsHash = contactHash(contacts);
  if (contactsHash) {
    if (!checkRate(`identity:contact:${contactsHash}`, 5)) {
      badRequest(res, lang, '提交太频繁，请稍后再试');
      return;
    }
  }

  const rawQuestion = clean(body.question, 4000);
  if (!rawQuestion) {
    redirect(res, withLang(`${boardPath}?notice=error`, lang));
    return;
  }

  const message = {
    id: state.nextId++,
    channel: channel.id,
    createdAt: new Date().toISOString(),
    updatedAt: new Date().toISOString(),
    reviewedAt: null,
    name: clean(body.name, 80),
    contacts,
    contactHash: contactsHash,
    question: rawQuestion,
    answer: '',
    answerVisible: false,
    featured: false,
    attachments: [],
    status: 'pending',
    clientIp: ip,
    userAgent: cleanUserAgent(single(req.headers['user-agent'])),
    submitterId,
  };

  await prepareMessageUploads(message);
  if (!message.question) {
    redirect(res, withLang(`${boardPath}?notice=error`, lang));
    return;
  }

  state.messages.push(message);
  await save();
  redirect(res, withLang(`${boardPath}?notice=thanks`, lang));
}

async function handleAdminLogin(req, res, body, lang) {
  if (!safeEqual(single(body.csrf), req.session.csrf)) {
    badRequest(res, lang, 'CSRF 校验失败');
    return;
  }

  const username = clean(body.username, 80);
  const password = String(body.password ?? '');
  if (!safeEqual(username, config.adminUser) || !safeEqual(password, config.adminPassword)) {
    await new Promise((resolve) => setTimeout(resolve, 300));
    sendHtml(res, 401, loginPage(lang, 'invalid_credentials', req.session));
    return;
  }

  const newId = token(32);
  const now = Date.now();
  const next = {
    id: newId,
    csrf: token(32),
    admin: true,
    createdAt: now,
    expiresAt: now + config.sessionTtlMs,
  };
  sessions.delete(req.session.id);
  sessions.set(newId, next);
  req.session = next;
  const flags = `Path=/; HttpOnly; SameSite=Lax${isSecure(req) ? '; Secure' : ''}`;
  appendHeader(res, 'Set-Cookie', `${config.sessionName}=${newId}; ${flags}`);
  redirect(res, '/admin');
}

function requireAdmin(req, res) {
  if (!req.session.admin) {
    redirect(res, '/admin/login?error=1');
    return false;
  }
  return true;
}

async function handleAdminMessage(req, res, id, body, lang) {
  if (!requireAdmin(req, res)) return;
  if (!safeEqual(single(body.csrf), req.session.csrf)) {
    badRequest(res, lang, 'CSRF 校验失败');
    return;
  }

  const message = state.messages.find((m) => Number(m.id) === Number(id));
  if (!message) {
    notFound(res, lang, '留言不存在');
    return;
  }

  const action = clean(body.action, 40);
  const now = new Date().toISOString();
  const filterStatus = clean(body.filter_status, 20) || 'all';
  const filterQ = clean(body.filter_q, 80);
  const filterBoard = clean(body.filter_board, 30) || 'all';

  // 彻底删除：连记录本身和它占用的图片一起抹掉，只对「已删除」开放，
  // 避免在待审/已显示的卡片上一键吃掉在线内容。
  if (action === 'purge') {
    if (message.status !== 'deleted') {
      const blocked = new URLSearchParams({
        status: filterStatus,
        q: filterQ,
        board: filterBoard,
        notice: 'purge_blocked',
      });
      redirect(res, withLang(`/admin?${blocked.toString()}`, lang));
      return;
    }
    const images = await purgeMessageUploads(message);
    state.messages = state.messages.filter((item) => Number(item.id) !== Number(message.id));
    await save();
    console.log(`purged message #${message.id} channel=${message.channel} images=${images}`);
    const params = new URLSearchParams({
      status: filterStatus,
      q: filterQ,
      board: filterBoard,
      notice: 'purged',
    });
    redirect(res, withLang(`/admin?${params.toString()}`, lang));
    return;
  }

  if (['save', 'approve', 'reject', 'restore'].includes(action)) {
    const contactResult = readContactFields(body);
    if (!contactResult.ok) {
      const params = new URLSearchParams({ status: filterStatus, q: filterQ, board: filterBoard, notice: 'invalid_contact' });
      redirect(res, withLang(`/admin?${params.toString()}`, lang));
      return;
    }
    message.question = clean(body.question, 4000) || message.question;
    message.name = clean(body.name, 80);
    message.contacts = contactResult.contacts;
    message.contactHash = contactHash(contactResult.contacts);
    message.answer = clean(body.answer, 4000);
    message.answerVisible = single(body.answer_visible) === '1';
    message.featured = single(body.featured) === '1';
    await prepareMessageUploads(message);
  }

  if (action === 'approve') {
    if (!message.question) {
      badRequest(res, lang, '留言内容不能为空');
      return;
    }
    message.status = 'approved';
    message.reviewedAt = now;
  } else if (action === 'reject') {
    message.status = 'rejected';
    message.reviewedAt = now;
  } else if (action === 'delete') {
    for (const uploadId of normalizeAttachmentIds(message.attachments)) {
      await deleteUpload(uploadId);
    }
    message.attachments = [];
    message.status = 'deleted';
    message.reviewedAt = now;
  } else if (action === 'restore') {
    message.status = 'approved';
    message.reviewedAt = now;
  } else if (action === 'save') {
    message.updatedAt = now;
  }

  message.updatedAt = now;
  await save();
  const notice = {
    save: 'saved',
    approve: 'approved',
    reject: 'rejected',
    restore: 'restored',
    delete: 'deleted',
  }[action] || 'saved';
  const params = new URLSearchParams({ status: filterStatus, q: filterQ, notice });
  if (filterBoard !== 'all') params.set('board', filterBoard);
  redirect(res, withLang(`/admin?${params.toString()}`, lang));
}

async function handleUploadPost(req, res) {
  if (!sameOrigin(req)) {
    sendJson(res, 403, { ok: false, error: 'csrf_failed' });
    return;
  }
  let body;
  try {
    body = await readBody(req, config.maxImageBodyBytes);
  } catch (error) {
    sendJson(res, error.status || 413, { ok: false, error: error.status === 413 ? 'too_large' : 'invalid_image' });
    return;
  }

  if (!safeEqual(single(body.csrf), req.session.csrf)) {
    sendJson(res, 403, { ok: false, error: 'csrf_failed' });
    return;
  }
  if (!checkRate(`upload:${clientIp(req)}:${req.session.id}`, 30)) {
    sendJson(res, 429, { ok: false, error: 'rate_limited' });
    return;
  }

  try {
    const meta = await saveUpload(single(body.data), single(body.name));
    sendJson(res, 201, {
      ok: true,
      id: meta.id,
      url: `/uploads/${meta.id}`,
      mime: meta.mime,
      size: meta.size,
    });
  } catch (error) {
    const status = Number(error.status) || 500;
    sendJson(res, status, { ok: false, error: status === 500 ? 'upload_failed' : error.message });
  }
}

async function serveUpload(req, res, id) {
  const meta = await readUploadMeta(id);
  const file = meta ? uploadFilePath(id, meta.mime) : null;
  if (!file || !fs.existsSync(file)) {
    notFound(res, 'zh', '图片不存在');
    return;
  }
  const stat = fs.statSync(file);
  res.writeHead(200, {
    'content-type': meta.mime,
    'content-length': stat.size,
    'x-content-type-options': 'nosniff',
    'cache-control': 'private, max-age=86400',
    'content-security-policy': "default-src 'self'; img-src 'self'",
  });
  if (req.method === 'HEAD') {
    res.end();
    return;
  }
  fs.createReadStream(file).pipe(res);
}

async function handle(req, res) {
  ensureSession(req, res);
  const url = new URL(req.url, 'http://localhost');
  const pathname = url.pathname.replace(/\/+$/, '') || '/';
  const lang = resolveLang(req, url);
  if (url.searchParams.get('lang') || parseCookies(req.headers.cookie)[config.langCookieName] !== lang) {
    rememberLang(req, res, lang);
  }

  if (req.method === 'GET' || req.method === 'HEAD') {
    if (pathname === '/' || pathname === '/index.html') {
      sendHtml(res, 200, publicPage(req.session, lang, DEFAULT_CHANNEL, noticeStatus(url.searchParams.get('notice'))));
      return;
    }
    const boardMatch = pathname.match(/^\/c\/([A-Za-z0-9_-]+)$/);
    if (boardMatch) {
      if (!channelExists(boardMatch[1])) {
        redirect(res, withLang('/?notice=error', lang));
        return;
      }
      sendHtml(res, 200, publicPage(req.session, lang, boardMatch[1], noticeStatus(url.searchParams.get('notice'))));
      return;
    }
    if (pathname === '/health') {
      const body = JSON.stringify({
        ok: true,
        messages: state.messages.length,
        boards: CHANNELS.map((channel) => ({
          id: channel.id,
          messages: state.messages.filter((m) => m.channel === channel.id).length,
        })),
      });
      res.writeHead(200, { 'content-type': 'application/json; charset=utf-8' });
      res.end(req.method === 'HEAD' ? undefined : body);
      return;
    }
    if (pathname === '/robots.txt') {
      res.writeHead(200, { 'content-type': 'text/plain; charset=utf-8' });
      res.end(req.method === 'HEAD' ? undefined : 'User-agent: *\nAllow: /\nDisallow: /admin\n');
      return;
    }
    if (pathname === '/favicon.ico') {
      res.writeHead(204, { 'content-type': 'image/png' });
      res.end();
      return;
    }
    if (pathname === '/admin' || pathname === '/admin/') {
      if (req.session.admin) {
        sendHtml(
          res,
          200,
          adminPage(
            req.session,
            lang,
            url.searchParams.get('status') || 'all',
            url.searchParams.get('q') || '',
            noticeStatus(url.searchParams.get('notice')),
            url.searchParams.get('board') || 'all'
          )
        );
      } else {
        sendHtml(res, 200, loginPage(lang, null, req.session));
      }
      return;
    }
    if (pathname === '/admin/login') {
      const flash = url.searchParams.get('error') ? 'not_logged_in' : '';
      sendHtml(res, 200, loginPage(lang, flash, req.session));
      return;
    }
    if (pathname.startsWith('/uploads/')) {
      await serveUpload(req, res, pathname.replace('/uploads/', ''));
      return;
    }
    notFound(res, lang);
    return;
  }

  if (req.method === 'POST') {
    if (pathname === '/uploads.json') {
      await handleUploadPost(req, res);
      return;
    }

    let body;
    try {
      body = await readBody(req);
    } catch (error) {
      badRequest(res, lang, error.message || '无法解析请求');
      return;
    }

    const postBoard = single(body.board);
    const boardPathMatch = pathname.match(/^\/c\/([A-Za-z0-9_-]+)$/);
    if (boardPathMatch || pathname === '/' || pathname === '/index.html' || pathname === '/messages') {
      const channelId = boardPathMatch ? boardPathMatch[1] : postBoard || DEFAULT_CHANNEL;
      if (!channelExists(channelId)) {
        notFound(res, lang, '频道不存在');
        return;
      }
      await handlePublicPost(req, res, body, lang, channelId);
      return;
    }
    if (pathname === '/admin/login') {
      await handleAdminLogin(req, res, body, lang);
      return;
    }
    if (pathname === '/admin/logout') {
      if (safeEqual(single(body.csrf), req.session.csrf)) {
        sessions.delete(req.session.id);
      }
      redirect(res, '/');
      return;
    }

    const adminMessageMatch = pathname.match(/^(?:\/c\/([A-Za-z0-9_-]+))?\/messages\/(\d+)$/);
    if (adminMessageMatch) {
      const boardSlug = adminMessageMatch[1];
      if (boardSlug && !channelExists(boardSlug)) {
        notFound(res, lang, '频道不存在');
        return;
      }
      await handleAdminMessage(req, res, adminMessageMatch[2], body, lang);
      return;
    }

    notFound(res, lang, '接口不存在');
    return;
  }

  res.writeHead(405, { 'content-type': 'text/plain; charset=utf-8', allow: 'GET,POST' });
  res.end('Method Not Allowed');
}

const server = http.createServer((req, res) => {
  handle(req, res).catch((error) => {
    console.error('request failed', error);
    if (!res.headersSent) {
      sendHtml(res, 500, simplePage('zh', t('zh', 'server_error'), t('zh', 'server_error'), t('zh', 'server_error_note'), '/'));
    } else {
      res.end();
    }
  });
});

await loadState();
await fsp.mkdir(config.dataDir, { recursive: true });
await fsp.mkdir(uploadDir, { recursive: true });
await cleanupUploads();
setInterval(() => {
  cleanupUploads();
}, 6 * 60 * 60 * 1000).unref();
server.listen(config.port, config.host, () => {
  console.log(`message board listening on http://${config.host}:${config.port}`);
  console.log(`state file ${statePath}`);
  console.log(`upload dir ${uploadDir}`);
  console.log(`boards ${CHANNELS.map((channel) => `${channel.logo}${channel.id}`).join(' ')}`);
  if (saveQueued) console.warn('state save still queued');
});
