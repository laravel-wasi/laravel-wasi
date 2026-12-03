<?php
// Run in a scratch directory with these Composer packages: illuminate/console v12.69.3,
// illuminate/events ^12, nesbot/carbon 3.14.2, dragonmantank/cron-expression v3.6.0.
// Download Laravel Classic 13.x's ScheduleListCommand.php beside this script from
// https://raw.githubusercontent.com/laravel/framework/13.x/src/Illuminate/Console/Scheduling/ScheduleListCommand.php
// The 13.x renderer runs against the 12.x dependencies on PHP 8.2 and adds on_one_server.
// Generate with: php schedule-list.php > schedule-list.json
require __DIR__.'/vendor/autoload.php';
require __DIR__.'/ScheduleListCommand.php';

use Illuminate\Console\Scheduling\Event;
use Illuminate\Console\Scheduling\CallbackEvent;
use Illuminate\Console\Scheduling\EventMutex;
use Illuminate\Console\Scheduling\ScheduleListCommand;
use Illuminate\Console\OutputStyle;
use Illuminate\Support\Carbon;
use Illuminate\Support\Collection;
use Symfony\Component\Console\Input\ArrayInput;
use Symfony\Component\Console\Output\BufferedOutput;

$mutex = new class implements EventMutex {
    public function create(Event $event) { return true; }
    public function exists(Event $event) { return false; }
    public function forget(Event $event) {}
};
$command = new class extends ScheduleListCommand {
    public function json(array $events): array {
        $output = new BufferedOutput;
        $this->output = new OutputStyle(new ArrayInput([]), $output);
        $this->displayJson(new Collection($events), new DateTimeZone('UTC'));
        return json_decode($output->fetch(), true, flags: JSON_THROW_ON_ERROR);
    }
};
$cases = [
    ['2026-10-05T08:00:00Z', '* * * * *'],
    ['2026-10-05T08:00:47Z', '* * * * *'],
    ['2026-10-05T08:00:59.900000Z', '* * * * *'],
    ['2026-10-05T08:00:00Z', '0 9 * * *'],
    ['2026-10-05T08:00:00Z', '0 0 * * *'],
    ['2026-10-05T08:00:00Z', '0 8 * * MON'],
    ['2026-10-05T08:00:00Z', '0 8 1 * *'],
    ['2026-10-05T08:00:00Z', '0 8 1 1 *'],
    ['2026-10-05T08:00:00Z', '0 8 29 2 *'],
    ['2026-01-31T00:00:00Z', '0 0 L * *'],
    ['2026-01-31T00:00:00Z', '0 0 1 3 *'],
    ['2024-02-29T00:00:00Z', '0 0 28 2 *'],
    ['2026-10-05T08:00:00Z', '* * * * *', 1],
    ['2026-10-05T08:00:17Z', '* * * * *', 2],
    ['2026-10-05T08:00:15Z', '* * * * *', 5],
    ['2026-10-05T08:00:15.900000Z', '* * * * *', 5],
    ['2026-10-05T08:00:47Z', '* * * * *', 10],
    ['2026-10-05T08:00:47Z', '* * * * *', 15],
    ['2026-10-05T08:00:47Z', '* * * * *', 20],
    ['2026-10-05T08:00:47Z', '* * * * *', 30],
    ['2026-10-05T08:00:59.900000Z', '* * * * *', 1],
    ['2026-10-05T08:00:59Z', '0 8 * * MON', 10],
    ['2026-10-05T08:01:01Z', '0 8 * * MON', 10],
    ['2026-10-04T08:00:17Z', '* * * * MON', 5],
];
$fixtures = [];
foreach ($cases as $case) {
    [$now, $expression] = $case;
    $seconds = $case[2] ?? null;
    Carbon::setTestNow(Carbon::parse($now));
    $event = new CallbackEvent($mutex, fn () => null, [], 'UTC');
    if ($seconds !== null) {
        $method = match ($seconds) {
            1 => 'everySecond', 2 => 'everyTwoSeconds', 5 => 'everyFiveSeconds',
            10 => 'everyTenSeconds', 15 => 'everyFifteenSeconds',
            20 => 'everyTwentySeconds', 30 => 'everyThirtySeconds',
        };
        $event->$method();
    }
    $event->name('probe')->cron($expression)->environments(['production', 'staging']);
    $fixtures[] = ['now' => $now, 'expression' => $expression, 'repeat_seconds' => $seconds, 'rows' => $command->json([$event])];
}
echo json_encode($fixtures, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES)."\n";
