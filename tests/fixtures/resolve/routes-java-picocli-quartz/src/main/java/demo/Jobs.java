package demo;

import static org.quartz.CronScheduleBuilder.cronSchedule;
import static org.quartz.JobBuilder.newJob;
import static org.quartz.TriggerBuilder.newTrigger;
import org.quartz.*;

public class Jobs {
    void start(Scheduler scheduler) throws SchedulerException {
        scheduler.scheduleJob(newJob(Cleanup.class).build(),
            newTrigger().withSchedule(cronSchedule("0 0 3 * * ?")).build());
    }
}
