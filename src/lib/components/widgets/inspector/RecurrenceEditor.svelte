<script>
  import { untrack } from 'svelte';
  import * as Select from '#lib/components/ui/select';
  import * as RadioGroup from '#lib/components/ui/radio-group';
  import * as ToggleGroup from '#lib/components/ui/toggle-group';
  import { Checkbox } from '#lib/components/ui/checkbox';
  import { Label } from '#lib/components/ui/label';
  import { Button } from '#lib/components/ui/button';
  import { Input } from '#lib/components/ui/input';

  let { value = '', onconfirm, oncancel, draftOnly = false, onDraftChange = null } = $props();

  function parseRrule(s) {
    const def = {
      mode: 'none', weeklyDays: ['MO'], monthlyMode: 'day', monthlyDay: 1,
      ordinalPos: 1, ordinalWd: 'SU', yearlyMonth: 1, yearlyUseOrdinal: false,
      minuteInterval: 15,
    };
    if (!s) return def;
    const raw = s.replace(/^RRULE:/, '');
    const p = {};
    raw.split(';').forEach(part => {
      const [k, v] = part.split('=');
      if (k) p[k.trim()] = (v || '').trim();
    });
    const freq = p.FREQ || '';
    const interval = parseInt(p.INTERVAL || '1', 10);
    const byday = p.BYDAY || '';
    const bymonthday = parseInt(p.BYMONTHDAY || '0', 10);
    const bymonth = parseInt(p.BYMONTH || '0', 10);

    if (freq === 'MINUTELY') return { ...def, mode: 'minutely', minuteInterval: interval };
    if (freq === 'HOURLY') return { ...def, mode: 'hourly' };
    if (freq === 'DAILY') return { ...def, mode: 'daily' };
    if (freq === 'WEEKLY') {
      if (byday === 'MO,TU,WE,TH,FR') return { ...def, mode: 'weekdays' };
      if (byday === 'SA,SU') return { ...def, mode: 'weekends' };
      const wMode = interval >= 2 ? 'biweekly' : 'weekly';
      return { ...def, mode: wMode, weeklyDays: byday.split(',').filter(Boolean) };
    }
    if (freq === 'MONTHLY') {
      const mMode = interval === 3 ? 'quarterly' : interval === 6 ? 'semiannual' : 'monthly';
      if (byday && /^-?\d/.test(byday)) {
        const m = byday.match(/^(-?\d+)([A-Z]{2})$/);
        const ordinalPos = m ? parseInt(m[1]) : 1;
        const ordinalWd = m ? m[2] : 'SU';
        return { ...def, mode: mMode, monthlyMode: 'ordinal', ordinalPos, ordinalWd };
      }
      return { ...def, mode: mMode, monthlyMode: 'day', monthlyDay: bymonthday || 1 };
    }
    if (freq === 'YEARLY') {
      if (byday && /^-?\d/.test(byday)) {
        const m = byday.match(/^(-?\d+)([A-Z]{2})$/);
        const ordinalPos = m ? parseInt(m[1]) : 1;
        const ordinalWd = m ? m[2] : 'SU';
        return {
          ...def, mode: 'yearly', yearlyMonth: bymonth || 1,
          yearlyUseOrdinal: true, ordinalPos, ordinalWd,
        };
      }
      return { ...def, mode: 'yearly', yearlyMonth: bymonth || 1 };
    }
    return def;
  }

  const init = untrack(() => parseRrule(value));
  let mode = $state(init.mode);
  let minuteInterval = $state(init.minuteInterval);
  let weeklyDays = $state(init.weeklyDays);
  let monthlyMode = $state(init.monthlyMode);
  let monthlyDay = $state(init.monthlyDay);
  let ordinalPos = $state(init.ordinalPos);
  let ordinalWd = $state(init.ordinalWd);
  let yearlyMonth = $state(init.yearlyMonth);
  let yearlyUseOrdinal = $state(init.yearlyUseOrdinal);

  // @story foundation:UserStory_1775854098404
  // @ac foundation:AcceptanceCriterion_1780672136414
  function buildRrule() {
    if (mode === 'none') return '';
    if (mode === 'minutely') {
      const clamped = Math.min(59, Math.max(1, parseInt(String(minuteInterval), 10) || 1));
      return `FREQ=MINUTELY;INTERVAL=${clamped}`;
    }
    if (mode === 'hourly') return 'FREQ=HOURLY;INTERVAL=1';
    if (mode === 'daily') return 'FREQ=DAILY;INTERVAL=1';
    if (mode === 'weekdays') return 'FREQ=WEEKLY;INTERVAL=1;BYDAY=MO,TU,WE,TH,FR';
    if (mode === 'weekends') return 'FREQ=WEEKLY;INTERVAL=1;BYDAY=SA,SU';
    if (mode === 'weekly' || mode === 'biweekly') {
      const interval = mode === 'biweekly' ? 2 : 1;
      const days = weeklyDays.length ? weeklyDays.join(',') : 'MO';
      return `FREQ=WEEKLY;INTERVAL=${interval};BYDAY=${days}`;
    }
    if (mode === 'monthly' || mode === 'quarterly' || mode === 'semiannual') {
      const interval = mode === 'quarterly' ? 3 : mode === 'semiannual' ? 6 : 1;
      if (monthlyMode === 'ordinal') {
        return `FREQ=MONTHLY;INTERVAL=${interval};BYDAY=${ordinalPos}${ordinalWd}`;
      }
      return `FREQ=MONTHLY;INTERVAL=${interval};BYMONTHDAY=${monthlyDay}`;
    }
    if (mode === 'yearly') {
      if (yearlyUseOrdinal) {
        return `FREQ=YEARLY;INTERVAL=1;BYMONTH=${yearlyMonth};BYDAY=${ordinalPos}${ordinalWd}`;
      }
      return `FREQ=YEARLY;INTERVAL=1;BYMONTH=${yearlyMonth}`;
    }
    return '';
  }

  function confirm() { onconfirm(buildRrule()); }

  let hasStagedInitialValue = false;
  $effect(() => {
    if (!draftOnly) return;
    const nextValue = buildRrule();
    if (!hasStagedInitialValue) {
      hasStagedInitialValue = true;
      return;
    }
    onDraftChange?.(nextValue);
  });

  const WEEKDAYS = [
    { code: 'SU', label: 'D' }, { code: 'MO', label: 'S' }, { code: 'TU', label: 'T' },
    { code: 'WE', label: 'Q' }, { code: 'TH', label: 'Q' }, { code: 'FR', label: 'S' },
    { code: 'SA', label: 'S' },
  ];
  const MONTHS = [
    'jan.', 'fev.', 'mar.', 'abr.', 'mai.', 'jun.',
    'jul.', 'ago.', 'set.', 'out.', 'nov.', 'dez.',
  ];
  const ORDINALS = [
    { value: 1, label: 'primeiro(a)' }, { value: 2, label: 'segundo(a)' },
    { value: 3, label: 'terceiro(a)' }, { value: 4, label: 'quarto(a)' },
    { value: -1, label: 'último(a)' },
  ];
  const WD_OPTIONS = [
    { code: 'SU', label: 'Domingo' }, { code: 'MO', label: 'Segunda' },
    { code: 'TU', label: 'Terça' }, { code: 'WE', label: 'Quarta' },
    { code: 'TH', label: 'Quinta' }, { code: 'FR', label: 'Sexta' },
    { code: 'SA', label: 'Sábado' },
  ];
  const DAY_GRID = Array.from({ length: 31 }, (_, i) => i + 1);
</script>

<div class="rrule-editor">
    <!-- Frequência -->
    <div class="field-row">
      <span class="field-label">Frequência:</span>
      <Select.Root
        type="single"
        value={mode}
        onValueChange={(v) => { if (v) mode = v; }}
      >
        <Select.Trigger class="freq-select-trigger">
          {mode === 'none' ? 'Nunca' : mode === 'minutely' ? 'A Cada N Minutos' : mode === 'hourly' ? 'A Cada Hora' : mode === 'daily' ? 'Diariamente' : mode === 'weekdays' ? 'Dias de Semana' : mode === 'weekends' ? 'Fins de Semana' : mode === 'weekly' ? 'Semanalmente' : mode === 'biweekly' ? 'Quinzenalmente' : mode === 'monthly' ? 'Mensalmente' : mode === 'quarterly' ? 'A Cada 3 Meses' : mode === 'semiannual' ? 'A Cada 6 Meses' : 'Anualmente'}
        </Select.Trigger>
        <Select.Content>
          <Select.Item value="none">Nunca</Select.Item>
          <Select.Item value="minutely">A Cada N Minutos</Select.Item>
          <Select.Item value="hourly">A Cada Hora</Select.Item>
          <Select.Item value="daily">Diariamente</Select.Item>
          <Select.Item value="weekdays">Dias de Semana</Select.Item>
          <Select.Item value="weekends">Fins de Semana</Select.Item>
          <Select.Item value="weekly">Semanalmente</Select.Item>
          <Select.Item value="biweekly">Quinzenalmente</Select.Item>
          <Select.Item value="monthly">Mensalmente</Select.Item>
          <Select.Item value="quarterly">A Cada 3 Meses</Select.Item>
          <Select.Item value="semiannual">A Cada 6 Meses</Select.Item>
          <Select.Item value="yearly">Anualmente</Select.Item>
        </Select.Content>
      </Select.Root>
    </div>

    <!-- Minutos -->
    {#if mode === 'minutely'}
      <div class="field-row">
        <span class="field-label">A cada:</span>
        <Input
          class="minute-input"
          type="number"
          min="1"
          max="59"
          step="1"
          value={minuteInterval}
          oninput={(e) => {
            const raw = parseInt(e.currentTarget.value, 10);
            minuteInterval = isNaN(raw) ? 1 : Math.min(59, Math.max(1, raw));
          }}
        />
        <span class="field-label">minuto(s)</span>
      </div>
    {/if}

    <!-- Semanal: seletor de dias -->
    {#if mode === 'weekly' || mode === 'biweekly'}
      <ToggleGroup.Root
        type="multiple"
        value={weeklyDays}
        onValueChange={(v) => { if (v.length > 0) weeklyDays = v; }}
        class="weekday-grid"
      >
        {#each WEEKDAYS as wd}
          <ToggleGroup.Item value={wd.code} class="wd-btn" aria-label={wd.label}>
            {wd.label}
          </ToggleGroup.Item>
        {/each}
      </ToggleGroup.Root>
    {/if}

    <!-- Mensal / Trimestral / Semestral -->
    {#if mode === 'monthly' || mode === 'quarterly' || mode === 'semiannual'}
      <div class="monthly-options">
        <RadioGroup.Root
          value={monthlyMode}
          onValueChange={(v) => { if (v) monthlyMode = v; }}
          class="monthly-radio-group"
        >
          <div class="radio-row">
            <RadioGroup.Item value="day" id="monthly-mode-day" />
            <Label for="monthly-mode-day">Cada</Label>
          </div>
          {#if monthlyMode === 'day'}
            <ToggleGroup.Root
              type="single"
              value={String(monthlyDay)}
              onValueChange={(v) => { if (v) monthlyDay = parseInt(v, 10); }}
              class="day-grid"
            >
              {#each DAY_GRID as d}
                <ToggleGroup.Item value={String(d)} class="day-btn">
                  {d}
                </ToggleGroup.Item>
              {/each}
            </ToggleGroup.Root>
          {/if}
          <div class="radio-row">
            <RadioGroup.Item value="ordinal" id="monthly-mode-ordinal" />
            <Label for="monthly-mode-ordinal">No(a):</Label>
          </div>
        </RadioGroup.Root>
        {#if monthlyMode === 'ordinal'}
          <div class="ordinal-row">
            <Select.Root
              type="single"
              value={String(ordinalPos)}
              onValueChange={(v) => { if (v) ordinalPos = parseInt(v, 10); }}
            >
              <Select.Trigger class="ordinal-select-trigger">
                {ORDINALS.find((ordinal) => ordinal.value === ordinalPos)?.label ?? 'Primeiro'}
              </Select.Trigger>
              <Select.Content>
                {#each ORDINALS as o}
                  <Select.Item value={String(o.value)}>{o.label}</Select.Item>
                {/each}
              </Select.Content>
            </Select.Root>
            <Select.Root
              type="single"
              value={ordinalWd}
              onValueChange={(v) => { if (v) ordinalWd = v; }}
            >
              <Select.Trigger class="ordinal-select-trigger">
                {WD_OPTIONS.find((weekday) => weekday.code === ordinalWd)?.label ?? 'Domingo'}
              </Select.Trigger>
              <Select.Content>
                {#each WD_OPTIONS as wd}
                  <Select.Item value={wd.code}>{wd.label}</Select.Item>
                {/each}
              </Select.Content>
            </Select.Root>
          </div>
        {/if}
      </div>
    {/if}

    <!-- Anual -->
    {#if mode === 'yearly'}
      <ToggleGroup.Root
        type="single"
        value={String(yearlyMonth)}
        onValueChange={(v) => { if (v) yearlyMonth = parseInt(v, 10); }}
        class="month-grid"
      >
        {#each MONTHS as m, i}
          <ToggleGroup.Item value={String(i + 1)} class="month-btn">
            {m}
          </ToggleGroup.Item>
        {/each}
      </ToggleGroup.Root>
      <label class="checkbox-row" for="yearly-ordinal-check">
        <Checkbox
          id="yearly-ordinal-check"
          bind:checked={yearlyUseOrdinal}
        />
        <span>No(a):</span>
      </label>
      {#if yearlyUseOrdinal}
        <div class="ordinal-row">
          <Select.Root
            type="single"
            value={String(ordinalPos)}
            onValueChange={(v) => { if (v) ordinalPos = parseInt(v, 10); }}
          >
            <Select.Trigger class="ordinal-select-trigger">
              {ORDINALS.find((ordinal) => ordinal.value === ordinalPos)?.label ?? 'Primeiro'}
            </Select.Trigger>
            <Select.Content>
              {#each ORDINALS as o}
                <Select.Item value={String(o.value)}>{o.label}</Select.Item>
              {/each}
            </Select.Content>
          </Select.Root>
          <Select.Root
            type="single"
            value={ordinalWd}
            onValueChange={(v) => { if (v) ordinalWd = v; }}
          >
            <Select.Trigger class="ordinal-select-trigger">
              {WD_OPTIONS.find((weekday) => weekday.code === ordinalWd)?.label ?? 'Domingo'}
            </Select.Trigger>
            <Select.Content>
              {#each WD_OPTIONS as wd}
                <Select.Item value={wd.code}>{wd.label}</Select.Item>
              {/each}
            </Select.Content>
          </Select.Root>
        </div>
      {/if}
    {/if}

    <!-- Botões -->
    {#if !draftOnly}
      <div class="btn-row">
        <Button type="button" variant="ghost" size="sm" onclick={oncancel}>Cancelar</Button>
        <Button type="button" variant="default" size="sm" onclick={confirm}>OK</Button>
      </div>
    {/if}
</div>

<style>
  .rrule-editor {
    display: flex;
    flex-direction: column;
    gap: 14px;
    font-family: var(--font-body);
    font-size: 13px;
    color: var(--color-neutral-active);
    padding: 10px 0;
  }

  .field-row {
    display: flex;
    align-items: center;
    gap: 10px;
  }

  .field-label { flex-shrink: 0; }

  :global(.freq-select-trigger),
  :global(.ordinal-select-trigger) {
    background: color-mix(in srgb, var(--color-white) 8%, transparent);
    border: none;
    border-radius: var(--radius);
    color: var(--color-neutral-active);
    font-family: var(--font-body);
    font-size: 13px;
    padding: 4px 8px;
    cursor: pointer;
    height: auto;
  }

  :global(.freq-select-trigger) {
    flex: 1;
  }

  :global(.ordinal-select-trigger) {
    flex: 1;
  }

  :global(.monthly-radio-group) {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  :global([data-slot="toggle-group"].weekday-grid) {
    display: flex;
    gap: 4px;
    justify-content: center;
  }

  :global([data-slot="toggle-group-item"].wd-btn) {
    width: 34px;
    height: 34px;
    border-radius: 50%;
    background: color-mix(in srgb, var(--color-white) 5%, transparent);
    font-size: 12px;
    font-weight: 600;
  }

  :global([data-slot="toggle-group-item"].wd-btn[data-state="on"]) {
    background: var(--color-interactive);
    color: var(--color-neutral-active);
  }

  .monthly-options {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .radio-row {
    display: flex;
    align-items: center;
    gap: 8px;
    cursor: pointer;
    color: var(--color-neutral-active);
  }


  :global([data-slot="toggle-group"].day-grid) {
    display: grid;
    grid-template-columns: repeat(7, 1fr);
    gap: 3px;
  }

  :global([data-slot="toggle-group-item"].day-btn) {
    padding: 4px 2px;
    border-radius: var(--radius);
    background: color-mix(in srgb, var(--color-white) 5%, transparent);
    font-size: 11px;
    text-align: center;
  }

  :global([data-slot="toggle-group-item"].day-btn[data-state="on"]) {
    background: var(--color-interactive);
    color: var(--color-neutral-active);
  }

  :global([data-slot="toggle-group"].month-grid) {
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: 4px;
  }

  :global([data-slot="toggle-group-item"].month-btn) {
    padding: 6px 4px;
    border-radius: var(--radius);
    background: color-mix(in srgb, var(--color-white) 5%, transparent);
    font-size: 12px;
    text-align: center;
  }

  :global([data-slot="toggle-group-item"].month-btn[data-state="on"]) {
    background: var(--color-interactive);
    color: var(--color-neutral-active);
  }

  :global([data-slot="input"].minute-input) {
    width: 60px;
    background: color-mix(in srgb, var(--color-white) 8%, transparent);
    border: none;
    color: var(--color-neutral-active);
    font-family: var(--font-body);
    font-size: 13px;
    padding: 4px 8px;
    text-align: center;
    height: auto;
    outline: none;
    box-shadow: none;
    appearance: textfield;
    -moz-appearance: textfield;
  }

  :global([data-slot="input"].minute-input::-webkit-inner-spin-button),
  :global([data-slot="input"].minute-input::-webkit-outer-spin-button) {
    opacity: 1;
  }

  .ordinal-row {
    display: flex;
    gap: 8px;
  }

  .checkbox-row {
    display: flex;
    align-items: center;
    gap: 8px;
    cursor: pointer;
    color: var(--color-neutral-active);
  }


  .btn-row {
    display: flex;
    gap: 10px;
    justify-content: flex-end;
    margin-top: 4px;
  }
</style>
