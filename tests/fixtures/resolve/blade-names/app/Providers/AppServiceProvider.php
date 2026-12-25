<?php
namespace App\Providers;

use Illuminate\Support\Facades\Blade;

class AppServiceProvider
{
    public function boot(): void
    {
        Blade::directive('money', function ($amount) {
            return "<?php echo number_format($amount); ?>";
        });
    }
}
